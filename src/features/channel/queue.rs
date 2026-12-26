//! Who may start a turn now: a rate limit and one running turn per conversation.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

use super::message::Message;

/// Rate limiter: a fixed window per conversation and one globally. Bursts of a thousand
/// messages stay bounded; excess messages are queued, not answered in parallel.
#[derive(Debug)]
pub struct RateLimits {
    per_conversation: u32,
    global: u32,
    window: Duration,
    pub(crate) started: Instant,
    conversation: HashMap<String, u32>,
    total: u32,
}

impl RateLimits {
    pub fn new(per_conversation: u32, global: u32, window: Duration) -> RateLimits {
        RateLimits {
            per_conversation,
            global,
            window,
            started: Instant::now(),
            conversation: HashMap::new(),
            total: 0,
        }
    }

    fn tick(&mut self) {
        if self.started.elapsed() >= self.window {
            self.started = Instant::now();
            self.conversation.clear();
            self.total = 0;
        }
    }

    /// Whether one message may start a turn now (and consumes a token).
    pub fn allow(&mut self, conversation: &str) -> bool {
        self.tick();
        let used = self
            .conversation
            .entry(conversation.to_string())
            .or_insert(0);
        if *used >= self.per_conversation || self.total >= self.global {
            return false;
        }
        *used += 1;
        self.total += 1;
        true
    }

    pub fn remaining(&self) -> u32 {
        self.global.saturating_sub(self.total)
    }
}

/// One conversation's work. A second message while a turn runs waits here; a
/// single-flight flag keeps two turns for one conversation from ever running.
#[derive(Debug, Default)]
pub struct Conversation {
    pub queue: VecDeque<Message>,
    pub running: bool,
    /// Messages whose final turn was logged but whose reply could not be sent
    /// yet (server unavailable): the fallback is retried once on the next turn.
    pub unsettled: VecDeque<String>,
}

/// The bounded set of conversations. `max_active` turns may run at once; the rest stay
/// queued.
#[derive(Debug, Default)]
pub struct Dispatcher {
    pub conversations: BTreeMap<String, Conversation>,
    active: usize,
    max_active: usize,
}

impl Dispatcher {
    pub fn new(max_active: usize) -> Dispatcher {
        Dispatcher {
            conversations: BTreeMap::new(),
            active: 0,
            max_active: max_active.max(1),
        }
    }

    /// Queue a message. Returns `false` when this conversation already has one
    /// running and the message has to wait (delivery `later`).
    pub fn push(&mut self, message: Message) -> bool {
        let entry = self
            .conversations
            .entry(message.conversation.clone())
            .or_default();
        let idle = !entry.running && entry.queue.is_empty();
        entry.queue.push_back(message);
        idle
    }

    /// Take the next message to run, respecting `max_active` and single flight.
    pub fn take_next(&mut self) -> Option<Message> {
        if self.active >= self.max_active {
            return None;
        }
        for entry in self.conversations.values_mut() {
            if !entry.running
                && let Some(message) = entry.queue.pop_front()
            {
                entry.running = true;
                self.active += 1;
                return Some(message);
            }
        }
        None
    }

    /// A turn ended: free its conversation and its slot.
    pub fn finish(&mut self, conversation: &str) {
        if let Some(entry) = self.conversations.get_mut(conversation) {
            entry.running = false;
        }
        self.active = self.active.saturating_sub(1);
    }

    pub fn active(&self) -> usize {
        self.active
    }

    /// Total queued messages, for `ctl status`'s queue depth.
    pub fn queued(&self) -> usize {
        self.conversations
            .values()
            .map(|entry| entry.queue.len())
            .sum()
    }

    pub fn size(&self) -> usize {
        self.conversations.len()
    }
}
