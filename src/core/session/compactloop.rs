//! The compaction half of the session loop.
// These private loop modules expose crate-visible helpers to the feature modules.
#![allow(clippy::redundant_pub_crate)]

use super::types::*;
use super::*;

impl Session {
    /// Compact the context if something asked for it: the `compact` tool, the `compact` verb, or
    /// the auto trigger at the configured fraction of the model's window.
    pub(crate) async fn maybe_compact(
        &mut self,
        rx: &mut Inbox,
    ) -> Result<Option<TurnEnd>, String> {
        // A background summary that is in applies first: whatever else this boundary would do,
        // it measures the context the summary leaves.
        if self.compact.request.is_none() && self.compact.background.is_some() {
            match self.collect_background(rx, false).await? {
                super::compactbg::Collected::Interrupted(end) => return Ok(Some(end)),
                super::compactbg::Collected::Applied => return Ok(None),
                super::compactbg::Collected::Running | super::compactbg::Collected::Dropped => {}
            }
        }
        if self.compact.request.is_none() {
            // Nothing to compact before the first step: the estimate would be little more than the
            // system prompt, and the "conversation" is the task alone.
            let has_history = self
                .log
                .events
                .iter()
                .any(|event| matches!(event.body, EventBody::StepStarted { .. }));
            if has_history && compact::plan(&self.log.events, self.cfg.compact_keep).is_some() {
                // The provider's own count is the honest size; the estimate
                // covers the step after a compaction. What the last request actually weighed: the
                // bytes a step sent are the bytes the provider refused, and an image is what makes
                // the two sizes disagree; before the first step the fold itself is the best measure.
                // Both are known after every step, so the whole log is only folded here when one
                // is not: before a resumed session's first step, and the step after a compaction.
                let (tokens, bytes) = match (
                    self.compact.last_prompt_tokens,
                    self.compact.last_request_bytes,
                ) {
                    (Some(tokens), Some(bytes)) => (tokens, bytes),
                    (tokens, bytes) => {
                        let folded = crate::log::fold::fold(&self.log.events, &self.log.dir)?;
                        let messages = folded.request_messages();
                        (
                            tokens.unwrap_or_else(|| compact::estimate_tokens(&messages)),
                            bytes.unwrap_or_else(|| compact::request_bytes(&messages)),
                        )
                    }
                };
                let window = self.features.models.window;
                // After a compaction that did not shrink anything, wait for the context to grow past
                // it instead of paying for a summary on every step. Each metric keeps its own floor.
                let above_floor = self.compact.floor.is_none_or(|floor| tokens > floor);
                let over_bytes = self.compact.byte_floor.is_none_or(|floor| bytes > floor);
                // The token count is what the provider billed, and it under-counts an image: a body
                // that is past the byte trigger is compacted even while the token count is low.
                let too_many_bytes =
                    over_bytes && compact::should_auto_bytes(self.cfg.compact_at_bytes, bytes);
                // The trigger that fired decides which floor a refusal sets, so a `Skipped` has to
                // say which size it judged.
                let metric = if too_many_bytes {
                    SizeMetric::Bytes
                } else {
                    SizeMetric::Tokens
                };
                let by_tokens = above_floor
                    && compact::should_auto(
                        window,
                        self.cfg.auto_compact_at,
                        self.cfg.compact_at_tokens,
                        tokens,
                    );
                // At the threshold with a summary already running, waiting for it is cheaper than
                // starting another. If it fails, the foreground compaction below runs as before.
                if by_tokens && !too_many_bytes && self.compact.background.is_some() {
                    match self.collect_background(rx, true).await? {
                        super::compactbg::Collected::Interrupted(end) => return Ok(Some(end)),
                        super::compactbg::Collected::Applied => return Ok(None),
                        super::compactbg::Collected::Running
                        | super::compactbg::Collected::Dropped => {}
                    }
                }
                if !too_many_bytes && !by_tokens && above_floor && self.background_due(tokens) {
                    self.start_background(tokens)?;
                }
                if too_many_bytes || by_tokens {
                    self.compact.request = Some(CompactRequest {
                        by: "auto",
                        focus: None,
                        immediate: false,
                        metric,
                        handoff: None,
                    });
                }
            }
        }
        let Some(request) = self.compact.request.take() else {
            return Ok(None);
        };
        self.run_compact(rx, &request).await
    }

    /// Run a requested compaction and report what it did.
    pub(crate) async fn run_compact(
        &mut self,
        rx: &mut Inbox,
        request: &CompactRequest,
    ) -> Result<Option<TurnEnd>, String> {
        match self.compact(rx, request).await {
            Ok(CompactRun::Applied(info)) => {
                self.ui_note(format!(
                    "» compacted through seq {}: ~{} → ~{} tokens ({} pinned) · cache restarts",
                    info.through_seq, info.tokens_before, info.tokens_after, info.pinned
                ));
                if info.tokens_after >= info.tokens_before {
                    self.ui_note(format!(
                        "» compact: it did not shrink the context (~{} → ~{} tokens); the event \
                         records both",
                        info.tokens_before, info.tokens_after
                    ));
                }
            }
            Ok(CompactRun::Nothing) => {
                self.ui_note("» compact: nothing old enough to summarise".to_string());
            }
            Ok(CompactRun::Skipped {
                before,
                would_be,
                metric,
            }) => {
                // A summary that cannot shrink the context buys nothing, so it is not requested
                // again until the context grows — in the size it was judged by.
                let first_refusal = metric.floor(&self.compact).is_none();
                let measured = match metric {
                    SizeMetric::Tokens => self.compact.last_prompt_tokens.unwrap_or(before),
                    SizeMetric::Bytes => self.compact.last_request_bytes.unwrap_or(before),
                };
                metric.set_floor(&mut self.compact, measured);
                // The unit is what the trigger compared; saying "tokens" about bytes would hide
                // which limit was hit.
                let (unit, measure) = match metric {
                    SizeMetric::Tokens => (
                        "tokens",
                        "the summary and pins would not be smaller than the range they replace",
                    ),
                    SizeMetric::Bytes => (
                        "bytes",
                        "the fold keeps the same images, so the body would not get smaller",
                    ),
                };
                let message = format!(
                    "automatic compaction skipped: {measure} (~{before} → ~{would_be} {unit})"
                );
                self.ui_note(format!("» compact skipped: {message}"));
                // One line in the log per episode, not one per step: the
                // exception is the decision, the repeats add nothing.
                if first_refusal {
                    self.record(EventBody::Error {
                        location: "compact".into(),
                        message,
                        retryable: false,
                        status: None,
                        attempt: None,
                        retry_in_ms: None,
                    })?;
                    self.sync();
                }
            }
            Ok(CompactRun::Stopped(reason)) => return Ok(Some(TurnEnd::Stopped(reason))),
            Ok(CompactRun::End) => return Ok(Some(TurnEnd::End)),
            Err(message) => {
                // A failed summary is not a failed turn: the context stays as
                // it was and the next step runs.
                self.record(EventBody::Error {
                    location: "compact".into(),
                    message,
                    retryable: true,
                    status: None,
                    attempt: None,
                    retry_in_ms: None,
                })?;
                self.sync();
            }
        }
        Ok(None)
    }

    /// The size of the request the fold would build with `preview` appended: tokens and bytes.
    ///
    /// The preview is pushed onto the log's own events for the fold and taken off again, rather
    /// than folded over a copy of the whole log.
    pub(crate) fn preview_sizes(&mut self, preview: &EventBody) -> Result<(u64, u64), String> {
        let seq = self
            .log
            .writer
            .next_seq()
            .map_err(|error| error.to_string())?;
        self.log.events.push(LogEvent::new(seq, preview.clone()));
        let folded = crate::log::fold::fold(&self.log.events, &self.log.dir);
        self.log.events.pop();
        let messages = folded?.request_messages();
        Ok((
            compact::estimate_tokens(&messages),
            compact::request_bytes(&messages),
        ))
    }

    /// Summarise the range and write the `compacted` event.
    pub(crate) async fn compact(
        &mut self,
        rx: &mut Inbox,
        request: &CompactRequest,
    ) -> Result<CompactRun, String> {
        // A foreground compaction replaces whatever a background one was going to apply.
        self.cancel_background();
        let Some(plan) = compact::plan(&self.log.events, self.cfg.compact_keep) else {
            return Ok(CompactRun::Nothing);
        };
        // The transcript is the fold of the range, not the raw events: a compaction that covers an
        // earlier one summarises its summary instead of losing it .
        let range = crate::log::fold::range_events(&self.log.events, plan.through_seq);
        let folded_range = crate::log::fold::fold(&range, &self.log.dir)?;
        // The summarising request shares the live request's prefix up to the cut, so it is served
        // from the session's prompt cache like any other step.
        let live = folded_range.request_messages();
        // Both numbers describe the whole request the provider sees, so asking
        // "did it shrink?" is a real question about the context.
        let whole = crate::log::fold::fold(&self.log.events, &self.log.dir)?;
        let whole_messages = whole.request_messages();
        let tokens_before = compact::estimate_tokens(&whole_messages);
        let bytes_before = compact::request_bytes(&whole_messages);
        let mut body = EventBody::Compacted {
            through_seq: plan.through_seq,
            summary: Payload::text(""),
            pinned_seqs: plan.pinned_seqs.clone(),
            by: request.by.to_string(),
            tokens_before,
            tokens_after: 0,
            cache_restart: true,
            provider: None,
            model: None,
        };
        // The smallest possible result: an empty summary. If even that is not smaller, no summary
        // can be, so an automatic compaction declines before paying for one. Which comparison
        // decides is the trigger's own: a body refused for its bytes is not helped by a summary
        // that only lowers a token count the provider never got to charge.
        let (smallest, smallest_bytes) = self.preview_sizes(&body)?;
        let would_shrink = match request.metric {
            SizeMetric::Tokens => smallest < tokens_before,
            SizeMetric::Bytes => smallest_bytes < bytes_before,
        };
        if request.by == "auto" && !would_shrink {
            return Ok(CompactRun::Skipped {
                before: match request.metric {
                    SizeMetric::Tokens => tokens_before,
                    SizeMetric::Bytes => bytes_before,
                },
                would_be: match request.metric {
                    SizeMetric::Tokens => smallest,
                    SizeMetric::Bytes => smallest_bytes,
                },
                metric: request.metric,
            });
        }

        self.ui_note(format!(
            "» compacting {} pinned message(s) through seq {} · ~{} tokens",
            plan.pinned_seqs.len(),
            plan.through_seq,
            tokens_before
        ));
        let summarising = self.capabilities(compact::summarise_request(
            &self.provider.client,
            &self.provider.model,
            &live,
            &self.tool_specs(),
            self.parallel_calls(),
            &self.cfg.compact_prompt,
            request.focus.as_deref(),
        ));
        // A reply with no text (a tool call from a host that ignored `tool_choice`) is asked for once
        // more; the second empty reply is an error.
        let mut tries = 0;
        let summary = loop {
            tries += 1;
            let assembler = match self.stream(rx, summarising.clone(), true).await? {
                StreamEnd::Assembled(assembler) => assembler,
                StreamEnd::Stopped(reason) => return Ok(CompactRun::Stopped(reason)),
                StreamEnd::End => return Ok(CompactRun::End),
                // A summary is tried once and has no budget to use, so it can never pause; if that ever
                // changes, a paused summary is a summary that did not happen.
                StreamEnd::Paused(_) => return Ok(CompactRun::End),
            };
            // The summary's tokens belong in the log like any step's, marked so a reader (and
            // `kelir ls`) can tell it is not a step of the turn; a retry is billed too.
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
                self.sync();
            }
            let summary = assembler.text.trim().to_string();
            if !summary.is_empty() || tries >= 2 {
                break summary;
            }
        };
        if summary.is_empty() {
            return Err("the summarising request returned no text".to_string());
        }
        if let EventBody::Compacted { summary: slot, .. } = &mut body {
            *slot = Payload::text(summary);
        }
        // The size after: fold the log as it *will* be, so the number in the
        // event is the one the next request is built from.
        let (tokens_after, bytes_after) = self.preview_sizes(&body)?;
        let shrank = match request.metric {
            SizeMetric::Tokens => tokens_after < tokens_before,
            SizeMetric::Bytes => bytes_after < bytes_before,
        };
        if request.by == "auto" && !shrank {
            return Ok(CompactRun::Skipped {
                before: match request.metric {
                    SizeMetric::Tokens => tokens_before,
                    SizeMetric::Bytes => bytes_before,
                },
                would_be: match request.metric {
                    SizeMetric::Tokens => tokens_after,
                    SizeMetric::Bytes => bytes_after,
                },
                metric: request.metric,
            });
        }
        if let EventBody::Compacted {
            tokens_after: slot, ..
        } = &mut body
        {
            *slot = tokens_after;
        }
        let pinned = plan.pinned_seqs.len();
        // A `source` message folded into the summary is no longer in the context: the watcher will say what
        // the file holds at the next boundary, even when its bytes did not change.
        self.features
            .sources
            .forget_folded(&self.log.events, plan.through_seq, &plan.pinned_seqs);
        // The compact tool's handoff happens after the summary: the current model wrote it (its cached
        // prefix is what the summarising request reused), and the next step runs on the target model.
        let mut handoff: Option<(String, String)> = None;
        let mut handoff_error: Option<String> = None;
        if let Some(target) = &request.handoff {
            match self.swap_model(target) {
                Ok(()) => {
                    handoff = Some((
                        self.provider.provider_name.clone(),
                        self.provider.model.clone(),
                    ));
                }
                Err(message) => handoff_error = Some(message),
            }
        }
        if let Some((provider, model)) = &handoff
            && let EventBody::Compacted {
                provider: slot_provider,
                model: slot_model,
                ..
            } = &mut body
        {
            *slot_provider = Some(provider.clone());
            *slot_model = Some(model.clone());
        }
        self.record(body)?;
        self.sync();
        if let Some((provider, model)) = &handoff {
            self.ui_note(format!("» handoff to {provider}/{model}"));
        }
        if let Some(message) = &handoff_error {
            self.record(EventBody::Error {
                location: "compact".into(),
                message: message.clone(),
                retryable: false,
                status: None,
                attempt: None,
                retry_in_ms: None,
            })?;
            self.ui_note(format!("» handoff failed: {message}"));
            self.sync();
        }
        // The next trigger measures the compacted fold, not the old size.
        self.compact.last_prompt_tokens = None;
        self.compact.last_request_bytes = None;
        self.compact.floor = None;
        self.compact.byte_floor = None;
        self.compact.background_failed = false;
        Ok(CompactRun::Applied(CompactedInfo {
            through_seq: plan.through_seq,
            tokens_before,
            tokens_after,
            pinned,
        }))
    }
}
