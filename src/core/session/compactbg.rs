//! Background compaction: the summary is asked for before the context is full, while the turn
//! goes on, so the turn only waits for it when the context reaches the threshold first.
//!
//! The trigger is `[compaction] background_at` of the automatic threshold (90% by default). The
//! summarising request is the one a foreground compaction would send for the same cut, built from
//! the log as it stood when it started; the log only grows, so that cut stays valid. When the
//! answer is in, the next `before_step` boundary applies it as a `compacted` event with
//! `by: "background"`, exactly as the foreground path writes one. If the context reaches the
//! threshold first, the boundary waits for the summary instead of starting a second one. A failed
//! or stale summary is dropped and the foreground path takes over at the threshold.
// These private loop modules expose crate-visible helpers to the feature modules.
#![allow(clippy::redundant_pub_crate)]

use super::types::*;
use super::*;

/// A summary that was asked for in the background and has not been applied yet.
pub(crate) struct Background {
    /// The cut it summarises, worked out from the log when it started.
    plan: compact::Plan,
    /// The newest `compacted` event's seq at the start: another compaction landing first makes
    /// this summary stale.
    after: Option<u64>,
    task: tokio::task::JoinHandle<
        Result<crate::provider::stream::Assembler, provider::ProviderError>,
    >,
}

/// What became of a background summary that was collected.
pub(crate) enum Collected {
    /// The summary is in the log.
    Applied,
    /// Nothing was applied (failed, stale, or it would not shrink the context); the foreground
    /// path decides from here.
    Dropped,
    /// Still running (only when not waiting).
    Running,
    /// A `stop` or `end` arrived while the boundary waited for it.
    Interrupted(TurnEnd),
}

fn last_compaction(events: &[LogEvent]) -> Option<u64> {
    events.iter().rev().find_map(|event| match event.body {
        EventBody::Compacted { .. } => Some(event.seq),
        _ => None,
    })
}

impl Session {
    /// Whether a background summary should start now: the context is past `background_at` of the
    /// automatic threshold but not at it, nothing else is running or queued, and the provider is
    /// not under a concurrency governor (a second request would go around its cap).
    pub(crate) fn background_due(&self, tokens: u64) -> bool {
        let at = self.cfg.compact_background_at;
        if at <= 0.0 || at >= 1.0 || self.compact.background.is_some() {
            return false;
        }
        if self.compact.background_failed || self.provider.governor.is_some() {
            return false;
        }
        let threshold = compact::auto_threshold(
            self.features.models.window,
            self.cfg.auto_compact_at,
            self.cfg.compact_at_tokens,
        );
        threshold > 0 && tokens >= (threshold as f64 * at).ceil() as u64 && tokens < threshold
    }

    /// Start the summary for the cut a compaction would make now, on its own task.
    pub(crate) fn start_background(&mut self, tokens: u64) -> Result<(), String> {
        let Some(plan) = compact::plan(&self.log.events, self.cfg.compact_keep) else {
            return Ok(());
        };
        let range = crate::core::fold::range_events(&self.log.events, plan.through_seq);
        let live = crate::core::fold::fold(&range, &self.log.dir)?.request_messages();
        let request = self.capabilities(compact::summarise_request(
            &self.provider.client,
            &self.provider.model,
            &live,
            &self.tool_specs(),
            self.parallel_calls(),
            &self.cfg.compact_prompt,
            None,
        ));
        let client = self.provider.client.clone();
        let task = tokio::spawn(async move { client.stream(&request).await });
        self.ui_note(format!(
            "» compacting in the background through seq {} · ~{tokens} tokens",
            plan.through_seq
        ));
        self.compact.background = Some(Background {
            plan,
            after: last_compaction(&self.log.events),
            task,
        });
        Ok(())
    }

    /// Drop a background summary that a foreground compaction makes pointless.
    pub(crate) fn cancel_background(&mut self) {
        if let Some(background) = self.compact.background.take() {
            background.task.abort();
        }
    }

    /// Apply the background summary if it is in; with `wait`, wait for it first, taking verbs.
    pub(crate) async fn collect_background(
        &mut self,
        rx: &mut Inbox,
        wait: bool,
    ) -> Result<Collected, String> {
        let Some(mut background) = self.compact.background.take() else {
            return Ok(Collected::Dropped);
        };
        if !background.task.is_finished() {
            if !wait {
                self.compact.background = Some(background);
                return Ok(Collected::Running);
            }
            self.ui_note("» waiting for the background compaction".to_string());
        }
        let mut inbox_open = true;
        let mut interrupt: Option<StreamEnd> = None;
        let joined = loop {
            tokio::select! {
                joined = &mut background.task => break joined,
                incoming = rx.recv(), if inbox_open => match incoming {
                    Some(incoming) => {
                        self.take_interrupt(incoming, &mut interrupt);
                        if let Some(end) = interrupt.take() {
                            // The summary keeps running: the next turn's boundary can still use it.
                            self.compact.background = Some(background);
                            return Ok(Collected::Interrupted(match end {
                                StreamEnd::Stopped(reason) => TurnEnd::Stopped(reason),
                                _ => TurnEnd::End,
                            }));
                        }
                    }
                    None => inbox_open = false,
                },
            }
        };
        let assembler = match joined {
            Ok(Ok(assembler)) => assembler,
            Ok(Err(error)) => return self.background_failed(&error.message),
            Err(error) => return self.background_failed(&error.to_string()),
        };
        // Billed whether or not it is applied, like a foreground summary.
        if let Some(usage) = &assembler.usage {
            self.record(EventBody::StepUsage(crate::log::event::Usage {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                cached_tokens: usage.cached_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                cost_usd: usage.cost_usd,
                allowance: usage.allowance.clone(),
                kind: Some("compact".into()),
            }))?;
            self.note_warnings();
        }
        let summary = assembler.text.trim().to_string();
        if summary.is_empty() {
            return self.background_failed("the summarising request returned no text");
        }
        if last_compaction(&self.log.events) != background.after {
            // Another compaction landed while this one ran: its cut is history.
            self.sync();
            return Ok(Collected::Dropped);
        }
        let plan = background.plan;
        let whole = crate::core::fold::fold(&self.log.events, &self.log.dir)?;
        let tokens_before = compact::estimate_tokens(&whole.request_messages());
        let mut body = EventBody::Compacted {
            through_seq: plan.through_seq,
            summary: Payload::text(summary),
            pinned_seqs: plan.pinned_seqs.clone(),
            by: "background".to_string(),
            tokens_before,
            tokens_after: 0,
            cache_restart: true,
            provider: None,
            model: None,
        };
        let (tokens_after, _) = self.preview_sizes(&body)?;
        if tokens_after >= tokens_before {
            self.sync();
            return Ok(Collected::Dropped);
        }
        if let EventBody::Compacted {
            tokens_after: slot, ..
        } = &mut body
        {
            *slot = tokens_after;
        }
        self.features
            .sources
            .forget_folded(&self.log.events, plan.through_seq, &plan.pinned_seqs);
        self.record(body)?;
        self.sync();
        self.ui_note(format!(
            "» compacted in the background through seq {}: ~{tokens_before} → ~{tokens_after} \
             tokens ({} pinned) · cache restarts",
            plan.through_seq,
            plan.pinned_seqs.len()
        ));
        self.compact.last_prompt_tokens = None;
        self.compact.last_request_bytes = None;
        self.compact.floor = None;
        self.compact.byte_floor = None;
        self.compact.background_failed = false;
        Ok(Collected::Applied)
    }

    /// A failed background summary is an `error` in the log and nothing more: the foreground path
    /// compacts at the threshold, and no second background summary starts before one is applied.
    fn background_failed(&mut self, message: &str) -> Result<Collected, String> {
        self.compact.background_failed = true;
        self.record(EventBody::Error {
            location: "compact".into(),
            message: format!(
                "background summary failed: {message}; the context is compacted when it reaches \
                 the threshold"
            ),
            retryable: true,
            status: None,
            attempt: None,
            retry_in_ms: None,
        })?;
        self.sync();
        Ok(Collected::Dropped)
    }
}
