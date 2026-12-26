//! The loop: fold → request → stream → log → tools → boundaries → repeat.
//! One session is one process and one append-only log.
//! Every verb that arrives on the session socket is logged and then applied at exactly one
//! [`Boundary`], never between a tool call and its result.
// These private loop modules expose crate-visible helpers to the feature modules.
#![allow(clippy::redundant_pub_crate)]

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;
use tokio::sync::{mpsc, oneshot};

use crate::VERSION;
use crate::config::{self, Config};
use crate::core::boundary::Cx;
use crate::core::compact;
use crate::core::features::models::{self, Fetch, begin_models};
use crate::core::ui::{Live, View};
use crate::core::verbs::{self, Boundary, Pending, Scheduler, Verb};
use crate::features::herdr::{Herdr, State as HerdrState};
use crate::ipc::{self, Incoming, Request, Response};
use crate::log::event::{
    Blobs, EventBody, EventLog, LogEvent, LoggedToolCall, Payload, SystemInfo, spill_payloads,
};
use crate::log::resume::{self, UnsettledCall};
use crate::provider::chat::ToolCall;
use crate::provider::keys;
use crate::provider::{self, Client};
use crate::tools::{self, Ctx, ToolOutcome};

/// How long a stopped call may take to report back before the session settles it on the
/// user's behalf. The kill is immediate; this is for the process tree to unwind.
const STOP_GRACE: Duration = Duration::from_millis(1500);
/// While a stop is settling, look for calls that started just after the kill
/// and take them down too.
const STOP_POLL: Duration = Duration::from_millis(25);
const SLOT_POLL: Duration = Duration::from_millis(100);
/// How long an idle session sleeps between looks for a metadata fetch that started with the session, so
/// `state` carries the provider's window as soon as it is there instead of at the next turn.
const IDLE_MODELS_WAIT: Duration = Duration::from_millis(100);

/// The exit code an interactive session leaves when the person asked for a fresh one
/// (`/new`): the process has ended its session and restored the terminal, and `main`
/// starts another in the same place. `EX_TEMPFAIL`, because nothing failed and the
/// shell must not treat the end of a `/new` session as an error.
pub const EXIT_RESTART: u8 = 75;

/// What a resume says to a log whose last turn ended cleanly but was never closed: the
/// model's last message is its own answer, and a request may not end on one.
const CONTINUE_NOTE: &str = "[kelir] the session was interrupted between turns; continue the task \
                             from where it stopped.";

#[cfg(test)]
mod tests;

mod boot;
mod compactbg;
mod compactloop;
mod lifecycle;
mod mainloop;
mod model;
pub mod options;
mod report;
mod toolloop;
mod turnloop;
pub(crate) mod types;
pub(crate) mod util;
mod verbloop;
mod view;

pub(crate) use self::boot::provider_base;
pub use self::boot::start;
pub use self::options::{Common, Deadline, Front, FrontStart, Options};
use self::types::*;
pub(crate) use self::util::*;

type Inbox = mpsc::UnboundedReceiver<Incoming>;

impl crate::core::features::mcp::McpCore for Session {
    fn record(&mut self, body: EventBody) -> Result<LogEvent, String> {
        Session::record(self, body)
    }
    fn sync(&mut self) {
        Session::sync(self);
    }
    fn disabled(&self) -> &BTreeSet<String> {
        &self.tools.disabled
    }
    fn live_calls(&self) -> &[String] {
        &self.tools.live_calls
    }
    fn turn(&self) -> u32 {
        self.run.turn
    }
    fn gates(&self) -> Option<Arc<crate::features::gates::Runner>> {
        self.features.gates.as_ref().and_then(|g| g.runner())
    }
    fn inbox(&self) -> Option<mpsc::UnboundedSender<Incoming>> {
        self.inbox.clone()
    }
}

impl crate::core::features::gates::GatesCore for Session {
    fn record(&mut self, body: EventBody) -> Result<LogEvent, String> {
        Session::record(self, body)
    }
    fn sync(&mut self) {
        Session::sync(self);
    }
    fn emit(&self, event: crate::core::ui::View) {
        Session::emit(self, event);
    }
    fn turn(&self) -> u32 {
        self.run.turn
    }
    fn tui(&self) -> bool {
        self.out.tui
    }
    fn task_from(&self) -> &'static str {
        Session::task_from(self)
    }
    fn gate_ctx(&self) -> crate::features::gates::GateCtx<'_> {
        Session::gate_ctx(self)
    }
    fn gates_config(&self) -> crate::core::features::gates::GatesConfig<'_> {
        crate::core::features::gates::GatesConfig {
            gates: &self.cfg.gates,
            project_gates: &self.cfg.project_gates,
            skills_dirs: &self.cfg.skills_dirs,
            trusted_projects: &self.cfg.trusted_projects,
            config_dir: Some(&self.log.config_dir),
            cwd: &self.ctx.cwd,
            shell: &self.cfg.shell,
            id: &self.log.id,
            dir: &self.log.dir,
        }
    }
    fn events(&self) -> &[LogEvent] {
        &self.log.events
    }
}

/// The fields a scheduled run hands to the loop, plus the resolved session id.
impl Session {
    /// Lend the MCP feature and the core to one operation without overlapping
    /// borrows: the feature is moved out for the duration and put straight back.
    pub(crate) fn mcp_do<R>(
        &mut self,
        f: impl FnOnce(&mut crate::core::features::mcp::Mcp, &mut Session) -> R,
    ) -> R {
        let mut mcp = self.features.mcp.take().expect("mcp feature");
        let result = f(&mut mcp, self);
        self.features.mcp = Some(mcp);
        result
    }

    /// Same borrow split for the gates feature as [`Session::mcp_do`].
    pub(crate) fn gates_do<R>(
        &mut self,
        f: impl FnOnce(&mut crate::core::features::gates::Gates, &mut Session) -> R,
    ) -> R {
        let mut gates = self.features.gates.take().expect("gates feature");
        let result = f(&mut gates, self);
        self.features.gates = Some(gates);
        result
    }

    /// Async counterpart to [`Session::gates_do`]: a closure returning a future
    /// that borrows its arguments cannot be named here, so call the feature
    /// method directly while it is taken out.
    pub(crate) async fn gates_prompt(
        &mut self,
        text: String,
        from: &str,
    ) -> Result<Option<String>, String> {
        let mut gates = self.features.gates.take().expect("gates feature");
        let result = gates.prompt(self, text, from).await;
        self.features.gates = Some(gates);
        result
    }

    pub(crate) async fn gates_call(
        &mut self,
        event: crate::features::gates::Event,
        tool: Option<&str>,
        payload: Value,
    ) -> Result<crate::features::gates::Verdict, String> {
        let mut gates = self.features.gates.take().expect("gates feature");
        let result = gates.gate(self, event, tool, payload).await;
        self.features.gates = Some(gates);
        result
    }

    pub(crate) async fn gates_start(&mut self) -> bool {
        let (provider, model, resumed) = (
            self.provider.provider_name.clone(),
            self.provider.model.clone(),
            self.run.resumed,
        );
        let mut gates = self.features.gates.take().expect("gates feature");
        let result = gates.start(self, &provider, &model, resumed).await;
        self.features.gates = Some(gates);
        result
    }

    pub(crate) async fn gates_end(&mut self, reason: &str) {
        let mut gates = self.features.gates.take().expect("gates feature");
        gates.end(self, reason).await;
        self.features.gates = Some(gates);
    }

    /// The date the session's frozen system prompt was rendered with (the
    /// `date:` line in its Environment block).
    pub(crate) fn rendered_date(&self) -> Option<String> {
        let text = self.log.events.iter().find_map(|event| {
            if let EventBody::SessionStarted { system, .. } = &event.body {
                system.text.resolve_text(&self.log.dir).ok()
            } else {
                None
            }
        })?;
        text.lines()
            .find_map(|line| line.strip_prefix("date: "))
            .map(str::trim)
            .filter(|date| {
                date.len() == 10 && date.as_bytes()[4] == b'-' && date.as_bytes()[7] == b'-'
            })
            .map(str::to_string)
    }

    /// Record the sources a resumed session owes its context: the new date if
    /// the day changed (the frozen system prompt keeps the old one, and the
    /// provider's cache lives in that prefix), then any source a scheduled
    /// run passed in explicitly.
    pub(crate) fn record_plan_sources(&mut self, resumed: bool) -> Result<(), String> {
        let mut sources: Vec<EventBody> = Vec::new();
        if resumed
            && self.kids.root.is_none()
            && let Some(clock) = crate::cli::named_run::clock_source_from(
                &self.log.events,
                &today(),
                self.rendered_date().as_deref(),
            )
        {
            sources.push(clock);
        }
        sources.extend(self.run.run_sources.clone());
        for source in sources {
            self.record(source)?;
        }
        Ok(())
    }

    /// `model` swaps the provider/model for the rest of the session: a thin
    /// delegation, so a verb remains a core decision and the state lives in the feature.
    pub(crate) fn swap_model(&mut self, target: &str) -> Result<(), String> {
        let before = self.provider.provider_name.clone();
        let result = {
            let Session {
                log:
                    Log {
                        writer,
                        blobs,
                        events,
                        dir,
                        id,
                        ..
                    },
                provider:
                    Provider {
                        model,
                        provider_name,
                        client,
                        active_provider,
                        governor,
                        ..
                    },
                out: Out { ui, json, .. },
                cfg,
                ctx,
                tally,
                features,
                ..
            } = self;
            let mut cx = Cx {
                writer,
                blobs,
                events,
                ui,
                cfg,
                dir,
                id,
                model,
                provider_name,
                client,
                active_provider,
                governor,
                ctx,
                tally,
                json: *json,
            };
            features.models.swap_model(target, &mut cx)
        };
        // A body field one provider refused is not a fact about the next: after a swap across
        // providers the new one starts with an untouched request body (a provider that takes
        // `reasoning_effort` must not have it stripped by the other's 400).
        if result.is_ok() && self.provider.provider_name != before {
            self.provider.refused_fields.clear();
        }
        if result.is_ok() {
            self.emit(View::Live(Live::ModelChanged {
                provider: self.provider.provider_name.clone(),
                model: self.provider.model.clone(),
            }));
        }
        result
    }
}
