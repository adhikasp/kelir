//! The tool half of the session loop: run a batch, settle a call, kill a tree.
// These private loop modules expose crate-visible helpers to the feature modules.
#![allow(clippy::redundant_pub_crate)]

use super::types::*;
mod policy;

use super::*;

impl Session {
    pub(crate) async fn run_tools(
        &mut self,
        rx: &mut Inbox,
        step: u32,
        calls: &[ToolCall],
    ) -> Result<Batch, String> {
        // `before_tool` gates: a deny settles the call as `denied` without running it; a rewrite replaces the
        let mut calls: Vec<ToolCall> = calls.to_vec();
        let mut vetoed: Vec<Option<(String, String)>> = vec![None; calls.len()];
        self.gates_do(|gates, _| gates.add_turn_tool_calls(calls.len() as u32));
        for index in 0..calls.len() {
            let name = calls[index].name.clone();
            if !self
                .features
                .gates
                .as_ref()
                .expect("gates feature")
                .gated(crate::features::gates::Event::BeforeTool, Some(&name))
            {
                continue;
            }
            let (args, veto) = crate::features::gates::apply_tool_verdict(
                self,
                &name,
                &calls[index].id,
                calls[index].args.clone(),
            )
            .await?;
            calls[index].args = args;
            if let Some(veto) = veto {
                vetoed[index] = Some(veto);
            }
        }
        let calls = &calls[..];
        let mut plan: Vec<(String, ToolCall)> = Vec::with_capacity(calls.len());
        for (index, call) in calls.iter().enumerate() {
            let seq = self
                .log
                .writer
                .next_seq()
                .map_err(|error| error.to_string())?;
            let dir_name = format!("{seq}-{step}-{}", index + 1);
            self.record(crate::log::event::call_start(
                &call.id,
                "tool",
                crate::log::event::CallInfo {
                    name: call.name.clone(),
                    input: Some(Payload::value(call.args.clone())),
                    dir: Some(dir_name.clone()),
                    ..crate::log::event::CallInfo::default()
                },
            ))?;
            let dir = dir_name;
            // The job registry: a call's output dir name is the id its `bg` reports carry, so the
            // session registers it before the shim starts.
            let _ = self.trust.issue_call(&dir, &call.id);
            plan.push((dir, call.clone()));
        }
        // What the stream did not start yet can start while the disk works. Nothing of a call runs before
        // its intent is durable: these processes do not know the command.
        if !self.tools.disabled.contains("bash") {
            let calls = calls.iter().zip(&vetoed);
            let bash = calls.filter(|(call, veto)| call.name == "bash" && veto.is_none());
            self.ctx.warm.prepare(&self.ctx, bash.count());
        }
        self.sync();
        // Documented test hook: die after the intent is durable, before any process started, which
        // is where a crash right after the log write lands.
        crash_at("tool_started");

        let count = plan.len();
        let (done_tx, mut done_rx) =
            mpsc::channel::<(usize, ToolOutcome, Duration)>(count.max(1) * 2);
        // A call whose gate closed before its task was polled never starts: that
        // is the `skipped` case.
        let gates: Vec<Arc<AtomicBool>> = (0..count)
            .map(|_| Arc::new(AtomicBool::new(false)))
            .collect();
        let mut handles = Vec::with_capacity(count);
        for (index, (dir, call)) in plan.iter().enumerate() {
            let ctx = self.ctx.clone();
            let dir = dir.clone();
            let name = call.name.clone();
            let args = call.args.clone();
            let disabled = self.tools.disabled.contains(&call.name);
            // `compact` is a native tool whose work is the session's: a request
            // for the next boundary, answered here like any other call.
            let preset = if let Some((gate, reason)) = &vetoed[index] {
                Some(ToolOutcome::denied(gate, reason))
            } else if disabled {
                Some(ToolOutcome::disabled(&name))
            } else if self.kids.brief && (name == "compact" || name == "edit") {
                // The tool list is the parent's, byte for byte (that is what lets the prefix hit its cache);
                // a brief answers, it does not change anything, so these two are refused by result.
                Some(ToolOutcome::error(format!(
                    "refused: this is a brief, a read-only side question on a snapshot; `{name}` is not available here. Answer from what you can read with bash"
                )))
            } else if name == "compact" {
                let focus = call
                    .args
                    .get("focus")
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
                    .filter(|focus| !focus.trim().is_empty());
                let provider = call.args.get("provider").and_then(|value| value.as_str());
                let model = call.args.get("model").and_then(|value| value.as_str());
                let target = handoff_target(provider, model).and_then(|target| {
                    if let Some(provider) =
                        provider.map(str::trim).filter(|value| !value.is_empty())
                    {
                        self.cfg
                            .provider(provider)
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(target)
                });
                match target {
                    Ok(handoff) => {
                        self.compact.request = Some(CompactRequest {
                            by: "agent",
                            focus: focus.clone(),
                            immediate: false,
                            metric: SizeMetric::Tokens,
                            handoff: handoff.clone(),
                        });
                        Some(ToolOutcome::ok(compact_queued(&focus, handoff.as_deref())))
                    }
                    Err(message) => Some(ToolOutcome::error(format!("compact: {message}"))),
                }
            } else {
                None
            };
            let gate = gates[index].clone();
            let tx = done_tx.clone();
            let call_id = call.id.clone();
            handles.push(tokio::spawn(async move {
                let started = Instant::now();
                let outcome = if gate.load(Ordering::SeqCst) {
                    ToolOutcome::skipped("stopped before it started")
                } else if let Some(preset) = preset {
                    preset
                } else {
                    tools::dispatch(&name, &args, &ctx, &dir, &call_id).await
                };
                let _ = tx.send((index, outcome, started.elapsed())).await;
            }));
        }
        drop(done_tx);
        // Documented test hook: die with the calls running and their side
        // effects already made, which is where a crash mid-tool lands.
        if crash_armed("mid_tool") {
            tokio::time::sleep(Duration::from_millis(150)).await;
            crash_now("mid_tool");
        }

        let mut slots: Vec<policy::Slot<(ToolOutcome, Duration), String, Instant>> =
            (0..count).map(|_| policy::Slot::empty()).collect();
        let mut batch = Batch::default();

        while policy::has_pending(&slots) {
            // A call whose own window ran out is settled here; the rest of the
            // batch is untouched.
            let now = Instant::now();
            for index in 0..count {
                let Some(end) = slots[index].deadline else {
                    continue;
                };
                if now < end || slots[index].result.is_some() {
                    continue;
                }
                let reason = slots[index].forced.as_deref().unwrap_or_default();
                let outcome = ToolOutcome::stopped(reason);
                if policy::settle(&mut slots[index], (outcome, Duration::ZERO)) {
                    handles[index].abort();
                    self.settle_call(&plan[index].1.id);
                }
            }
            if !policy::has_pending(&slots) {
                break;
            }
            tokio::select! {
                item = done_rx.recv() => match item {
                    Some((index, outcome, elapsed)) => {
                        if let Some(slot) = slots.get_mut(index)
                            && policy::settle(slot, (outcome, elapsed))
                            && let Some((_, call)) = plan.get(index)
                        {
                            self.settle_call(&call.id);
                        }
                    }
                    None => break,
                },
                incoming = rx.recv() => {
                    let Some(incoming) = incoming else { break };
                    let Some(pending) = self.accept(incoming) else { continue };
                    match pending.verb.clone() {
                        Verb::Stop { call: Some(id), reason } => {
                            let reason = reason.unwrap_or_default();
                            if let Some(index) = plan.iter().position(|(_, call)| call.id == id) {
                                gates[index].store(true, Ordering::SeqCst);
                                self.ctx.running.kill(&plan[index].0);
                                policy::request_stop(
                                    &mut slots[index],
                                    Some(reason),
                                    Instant::now() + STOP_GRACE,
                                );
                            }
                        }
                        Verb::Stop { call: None, reason } => {
                            let reason = reason.unwrap_or_default();
                            self.kill_batch(&plan, &mut slots, &gates, &reason);
                            batch.stopped = Some(reason);
                        }
                        Verb::Say { now: true, .. } => {
                            // Stop the running calls, settle, and let the
                            // message in at the after_tools boundary.
                            self.kill_batch(&plan, &mut slots, &gates, "");
                            self.scheduler.push(pending);
                        }
                        Verb::End => {
                            self.kill_batch(&plan, &mut slots, &gates, "");
                            batch.end = true;
                        }
                        _ => self.scheduler.push(pending),
                    }
                }
                _ = tokio::time::sleep(STOP_POLL), if slots.iter().any(|slot| slot.deadline.is_some()) => {
                    // A call that started just after the kill is taken down too,
                    // so no orphan keeps working after the turn moved on.
                    let reason = batch.stopped.as_deref().unwrap_or("");
                    self.retake(&plan, &mut slots, reason);
                }
            }
        }

        // Stop leftover workers before publishing. An unsettled slot gets a
        // fallback in the same ordered pass as the ordinary results.
        for handle in &handles {
            handle.abort();
        }
        // Every call of the batch has settled: none is a `stop --call` target
        // any more, and the next batch repopulates the list.
        self.tools.live_calls.clear();

        // Calls that became background jobs, recorded after the whole batch.
        let mut promoted: Vec<String> = Vec::new();
        for (index, ((dir, call), slot)) in plan.iter().zip(slots).enumerate() {
            let (mut outcome, elapsed, may_rewrite) =
                match policy::into_report(slot, batch.stopped.as_ref()) {
                    policy::Report::Finished((outcome, elapsed)) => (outcome, elapsed, true),
                    policy::Report::Forced(reason, result) => (
                        self.stopped_outcome(dir, &reason),
                        result.map_or(Duration::ZERO, |(_, duration)| duration),
                        false,
                    ),
                    policy::Report::Skipped(reason) => {
                        (ToolOutcome::skipped(reason), Duration::ZERO, false)
                    }
                    policy::Report::Missing => (
                        ToolOutcome::error(format!(
                            "tool task for call {} did not settle (panicked or cancelled)",
                            index + 1
                        )),
                        Duration::ZERO,
                        true,
                    ),
                };
            // `after_tool` gates may replace the result the model reads,
            // or append a note to it, but never rewrite a forced stop or skip.
            if may_rewrite
                && matches!(outcome.outcome.as_str(), "ok" | "error")
                && self
                    .features
                    .gates
                    .as_ref()
                    .expect("gates feature")
                    .gated(crate::features::gates::Event::AfterTool, Some(&call.name))
            {
                let payload = json!({
                    "tool": call.name,
                    "call_id": call.id,
                    "input": call.args,
                    "result": outcome.result,
                    "outcome": outcome.outcome,
                    "exit_code": outcome.exit_code,
                    "out_path": outcome.out_path,
                });
                if let crate::features::gates::Verdict::Rewrite(value) = self
                    .gates_call(
                        crate::features::gates::Event::AfterTool,
                        Some(&call.name),
                        payload,
                    )
                    .await?
                    && let Some(result) = value.get("result").and_then(Value::as_str)
                {
                    outcome.result =
                        crate::util::truncate_bytes(result, self.cfg.spill_limit.max(1024));
                }
            }
            // A failed call's tail row: the last line it printed, so the
            // transcript says *why* without unfolding anything. It is written
            // into the event, not recomputed by the view from the result blob.
            let tail = if outcome.outcome == "ok" && outcome.exit_code.unwrap_or(0) == 0 {
                String::new()
            } else {
                call_tail(&outcome)
                    .or_else(|| last_result_line(&outcome.result))
                    .unwrap_or_default()
            };
            self.record(crate::log::event::call_settle(
                &call.id,
                "tool",
                &outcome.outcome,
                crate::log::event::CallSettle::default()
                    .exit_code(outcome.exit_code)
                    .bytes(outcome.bytes)
                    .lines(outcome.lines)
                    .out_path(&outcome.out_path)
                    .spilled(outcome.spilled)
                    .result(outcome.result.clone().into())
                    .tail(tail),
            ))?;
            // A promoted call became a background job at this instant: a reader of the log should see the job, not
            // have to infer it from the `promoted` outcome.
            if outcome.outcome == "promoted" {
                promoted.push(dir.clone());
            }
            // The TUI renders its own line from the call-settled log event; only the
            // headless path prints here, so the painter is the only writer.
            if !self.out.json && !self.out.tui {
                let line = format!(
                    "→ {} {} · {} · {} B · {:.1}s",
                    call.name,
                    compact_input(&call.args),
                    outcome.outcome,
                    outcome.bytes,
                    elapsed.as_secs_f64()
                );
                // A child's stdout is its answer, which its parent reads: the progress lines go to stderr,
                // where the parent keeps them in the child's `host.err`.
                if self.kids.root.is_some() {
                    eprintln!("{line}");
                } else {
                    println!("{line}");
                }
            }
        }
        self.sync_soon();
        // Now that the batch's results are all in the log, a promoted call's job can be recorded
        for dir in promoted {
            if let Some(status) = crate::features::bg::Status::read(
                &crate::features::bg::status_path(&crate::paths::calls_dir(&self.log.dir), &dir),
            ) {
                let _ = self.note_bg(&status);
            }
        }
        // Documented test hook: die with the batch committed, which is where a
        crash_at("tool_settled");
        Ok(batch)
    }

    /// One call is done: it is no longer a target for `stop --call`.
    pub(crate) fn settle_call(&mut self, call_id: &str) {
        self.tools.live_calls.retain(|id| id != call_id);
    }

    /// The `stopped` result of a call that had already written output: the byte and line counts,
    /// the file, and the last 1 KB, so the model can pick up the partial work.
    pub(crate) fn stopped_outcome(&self, dir: &str, reason: &str) -> ToolOutcome {
        let out_path = self.ctx.call_dir(dir).join("out");
        match crate::log::spill::partial(&out_path) {
            Ok(partial) if partial.bytes > 0 => ToolOutcome::stopped_with_output(
                reason,
                &crate::util::path_string(&out_path),
                partial.bytes,
                partial.lines,
                &partial.tail,
            ),
            _ => ToolOutcome::stopped(reason),
        }
    }

    /// Kill every call that has a process, and gate the ones that do not.
    /// Calls already settled keep their real result.
    pub(crate) fn kill_batch(
        &self,
        plan: &[(String, ToolCall)],
        slots: &mut [policy::Slot<(ToolOutcome, Duration), String, Instant>],
        gates: &[Arc<AtomicBool>],
        reason: &str,
    ) {
        let running = self.ctx.running.keys();
        for (index, (dir, _)) in plan.iter().enumerate() {
            gates[index].store(true, Ordering::SeqCst);
            if slots[index].result.is_some() || slots[index].forced.is_some() {
                continue;
            }
            let forced = if running.iter().any(|key| key == dir) {
                self.ctx.running.kill(dir);
                Some(reason.to_string())
            } else {
                None
            };
            // The poll catches a process registered after its gate closed.
            policy::request_stop(&mut slots[index], forced, Instant::now() + STOP_GRACE);
        }
    }

    /// Take down calls that registered a process after the kill.
    pub(crate) fn retake(
        &self,
        plan: &[(String, ToolCall)],
        slots: &mut [policy::Slot<(ToolOutcome, Duration), String, Instant>],
        reason: &str,
    ) {
        let running = self.ctx.running.keys();
        for (index, (dir, _)) in plan.iter().enumerate() {
            if slots[index].result.is_some() || slots[index].deadline.is_none() {
                continue;
            }
            if running.iter().any(|key| key == dir) {
                self.ctx.running.kill(dir);
                policy::force_pending(&mut slots[index], reason.to_string());
            }
        }
    }

    /// Wait for a governor slot, polling (there is nothing to be told about: the slot appears
    /// when another process closes its handle). The status line says so while it lasts.
    pub(crate) async fn await_slot(
        &mut self,
        rx: &mut Inbox,
        governor: &crate::provider::governor::Governor,
        inbox_open: &mut bool,
    ) -> Result<SlotWait, String> {
        let mut announced = false;
        loop {
            if let Some(slot) = governor.try_acquire() {
                if announced {
                    self.emit(crate::tui::View::Live(crate::tui::Live::RetryingDone));
                }
                return Ok(SlotWait::Taken(Some(slot)));
            }
            if !announced {
                announced = true;
                let line = format!("waiting for a provider slot ({})", governor.slots());
                self.ui_note(format!("» {line} …"));
                self.emit(crate::tui::View::Live(crate::tui::Live::Retrying {
                    line,
                    until: Instant::now() + Duration::from_secs(86_400),
                    // A slot wait is not a provider retry: no status, no attempt,
                    // so the state row keeps saying what it was doing.
                    status: None,
                    attempt: 0,
                }));
            }
            match self.wait_for(rx, SLOT_POLL, inbox_open).await? {
                // The slot poll is a poll: a verb that ends the *wait* just means "look again", and the next
                // look takes the slot if it is free. The verb itself was already applied or queued.
                Waited::Timeout | Waited::Retry => {}
                Waited::End(end) => {
                    self.emit(crate::tui::View::Live(crate::tui::Live::RetryingDone));
                    return Ok(SlotWait::Interrupted(*end));
                }
            }
        }
    }

    /// Say what is happening and start the status line's countdown. The `error`
    /// event was already recorded, so NDJSON carries it; this is the human line.
    pub(crate) fn show_wait(&mut self, status: Option<u16>, wait: Duration, attempt: u32) {
        let line = crate::provider::retry::wait_line(status, wait, attempt);
        self.ui_note(format!("» {line}"));
        if !self.out.json && !self.out.tui {
            eprintln!("kelir: {line}");
        }
        self.emit(crate::tui::View::Live(crate::tui::Live::Retrying {
            line,
            until: Instant::now() + wait,
            status,
            attempt,
        }));
    }
}

#[cfg(test)]
mod policy_tests;
