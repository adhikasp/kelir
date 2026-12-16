//! `kelir peer`: find and message other running kelir sessions.
//! `ls` lists every live session with the facts that tell one from another
//! (state, task, cwd, name, Herdr pane); `send` delivers a `say` whose text
//! names the sender and the command to reply, and whose log `from` is
//! `peer:<sender-id>`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::features::herdr::ctx::PANE_FILE;
use crate::ipc::{self, Request};
use crate::main_cli::{PeerArgs, PeerCommand, PeerLsArgs, PeerSendArgs};

/// How long `hc ls --json` may take before pane names are left out.
const HC_TIMEOUT: Duration = Duration::from_millis(1500);

pub async fn peer(args: PeerArgs) -> u8 {
    match args.command {
        PeerCommand::Ls(args) => ls(args).await,
        PeerCommand::Send(args) => send(args).await,
    }
}

/// One running kelir session, as `kelir peer ls` sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    pub id: String,
    pub me: bool,
    pub state: String,
    pub kind: String,
    pub task: String,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub pane: Option<String>,
}

/// What `hc ls --json` says about one Herdr pane. Fail-open: no `hc`, no
/// field.
#[derive(Debug, Clone, Default, PartialEq)]
struct PaneInfo {
    name: Option<String>,
    place: Option<String>,
}

/// The session id this process is running inside, from the env its tool call
/// carries; `None` outside a kelir session.
pub fn own_session() -> Option<String> {
    for key in ["KELIR_PARENT", "KELIR_ROOT"] {
        if let Some(value) = crate::envs::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    crate::envs::var("KELIR_SESSION_DIR")
        .filter(|dir| !dir.trim().is_empty())
        .and_then(|dir| {
            PathBuf::from(dir)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
}

/// Session id → its first name in the names registry.
fn name_index() -> HashMap<String, String> {
    let mut names = HashMap::new();
    for listed in crate::features::names::list() {
        if let Ok(entry) = listed.entry {
            names.entry(entry.session).or_insert(listed.name);
        }
    }
    names
}

/// Live sessions on this machine, newest first. A session counts as live
/// when its log did not end and its socket accepts a connection.
pub async fn live_peers() -> Vec<Peer> {
    let own = own_session();
    let names = name_index();
    let mut peers = Vec::new();
    for id in crate::paths::sessions_newest_first() {
        let dir = crate::paths::session_dir(&id);
        let Ok(read) = crate::log::event::read_events(&dir.join("events.jsonl")) else {
            continue;
        };
        let ended = matches!(
            read.events.last().map(|event| &event.body),
            Some(crate::log::event::EventBody::SessionEnded { .. })
        );
        if ended || ipc::connect(&dir, &id).await.is_err() {
            continue;
        }
        let Some(node) = crate::features::children::cli::node_from(&id, &read.events, true) else {
            continue;
        };
        let cwd = read.events.iter().find_map(|event| match &event.body {
            crate::log::event::EventBody::SessionStarted { cwd, .. } => Some(cwd.clone()),
            _ => None,
        });
        let title = read
            .events
            .iter()
            .rev()
            .find_map(|event| match &event.body {
                crate::log::event::EventBody::SessionTitle { title } => Some(title.clone()),
                _ => None,
            });
        let pane = std::fs::read_to_string(dir.join(PANE_FILE))
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|pane| !pane.is_empty());
        let name = names.get(&id).cloned();
        peers.push(Peer {
            me: own.as_deref() == Some(id.as_str()),
            id,
            state: node.state,
            kind: node.kind,
            task: node.task,
            cwd,
            title,
            name,
            pane,
        });
    }
    peers
}

/// `hc ls --json`, parsed into address → pane info. Any failure is empty:
/// pane names are an aid, never a reason for `peer` to fail.
fn herdr_panes() -> HashMap<String, PaneInfo> {
    let argv = vec!["hc".to_string(), "ls".to_string(), "--json".to_string()];
    let Ok(output) = crate::provider::keys::run_command(&argv, HC_TIMEOUT) else {
        return HashMap::new();
    };
    parse_panes(&output).unwrap_or_default()
}

fn parse_panes(output: &str) -> Result<HashMap<String, PaneInfo>, String> {
    let value: Value = serde_json::from_str(output.trim())
        .map_err(|_| "`hc ls` printed something that is not JSON".to_string())?;
    let mut panes = HashMap::new();
    for terminal in value
        .get("terminals")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(address) = terminal.get("address").and_then(Value::as_str) else {
            continue;
        };
        panes.insert(
            address.to_string(),
            PaneInfo {
                name: terminal
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                place: terminal
                    .get("where")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
        );
    }
    Ok(panes)
}

async fn ls(args: PeerLsArgs) -> u8 {
    let peers = live_peers().await;
    let panes = if peers.iter().any(|peer| peer.pane.is_some()) {
        herdr_panes()
    } else {
        HashMap::new()
    };
    if args.json {
        let rows: Vec<Value> = peers.iter().map(|peer| peer_json(peer, &panes)).collect();
        println!("{}", Value::Array(rows));
    } else if peers.is_empty() {
        println!("no live kelir sessions");
    } else {
        for peer in &peers {
            println!("{}", render_peer(peer, &panes));
        }
    }
    0
}

fn peer_json(peer: &Peer, panes: &HashMap<String, PaneInfo>) -> Value {
    let pane = peer.pane.as_ref().map(|address| {
        let info = panes.get(address);
        json!({
            "address": address,
            "name": info.and_then(|info| info.name.clone()),
            "where": info.and_then(|info| info.place.clone()),
        })
    });
    json!({
        "id": peer.id,
        "me": peer.me,
        "state": peer.state,
        "kind": peer.kind,
        "task": peer.task,
        "cwd": peer.cwd,
        "title": peer.title,
        "name": peer.name,
        "pane": pane,
    })
}

fn render_peer(peer: &Peer, panes: &HashMap<String, PaneInfo>) -> String {
    let mark = if peer.me { "*" } else { " " };
    let mut line = format!("{mark} {}  {:<8} {:<8}", peer.id, peer.state, peer.kind);
    if let Some(name) = &peer.name {
        line.push_str(&format!(" name={name}"));
    }
    if let Some(address) = &peer.pane {
        line.push_str(&format!(" pane={address}"));
        if let Some(name) = panes.get(address).and_then(|info| info.name.as_ref()) {
            line.push_str(&format!("({name})"));
        }
    }
    if let Some(cwd) = &peer.cwd {
        line.push_str(&format!(" cwd={cwd}"));
    }
    let what = peer.title.as_deref().unwrap_or(&peer.task);
    if !what.is_empty() {
        line.push_str(&format!("  {what}"));
    }
    line
}

async fn send(args: PeerSendArgs) -> u8 {
    let text = args.text.join(" ");
    if text.trim().is_empty() {
        eprintln!("kelir: peer send: the message text is empty (write it in quotes)");
        return 2;
    }
    let peers = live_peers().await;
    let sender = own_session();
    let target = match resolve_target(&args.session, &peers).await {
        Ok(target) => target,
        Err(message) => {
            eprintln!("kelir: {message}");
            return 1;
        }
    };
    if sender.as_deref() == Some(target.id.as_str()) {
        eprintln!(
            "kelir: cannot send a peer message to this session itself ({})",
            target.id
        );
        return 1;
    }
    let sender_name = sender
        .as_deref()
        .and_then(|id| name_index().get(id).cloned());
    let body = compose_message(&text, sender.as_deref(), sender_name.as_deref());
    let from = sender
        .as_deref()
        .map_or_else(|| "peer".to_string(), |id| format!("peer:{id}"));
    let request = Request::new("say", json!({"text": body}), from);
    let dir = crate::paths::session_dir(&target.id);
    match ipc::request_with_token_file(&dir, &target.id, &request).await {
        Ok(response) => {
            println!("{}", response.line());
            if response.ok { 0 } else { 1 }
        }
        Err(error) => {
            eprintln!("kelir: session {} is not running ({error})", target.id);
            1
        }
    }
}

/// The text the target session reads: who sent it and the command that
/// answers it. Without a sender (called outside a kelir session) the message
/// is still delivered, just unattributed.
pub fn compose_message(text: &str, sender: Option<&str>, sender_name: Option<&str>) -> String {
    match sender {
        Some(id) => {
            let label = match sender_name.filter(|name| !name.is_empty()) {
                Some(name) => format!("{id} \"{name}\""),
                None => id.to_string(),
            };
            format!(
                "[peer message from {label}]\n{text}\n\nreply with: kelir peer send {id} \"<your reply>\""
            )
        }
        None => format!("[peer message]\n{text}"),
    }
}

/// Resolve `<session>` for `peer send`: a live session id/prefix/`latest`, a
/// named session, or a Herdr pane address or terminal name.
async fn resolve_target(spec: &str, peers: &[Peer]) -> Result<Peer, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("no session given (an id, a unique prefix, a name, or a Herdr pane)".into());
    }
    // 1. A live session id or a unique prefix of live ids.
    if spec != "latest" {
        let matches: Vec<&Peer> = peers
            .iter()
            .filter(|peer| peer.id == spec || peer.id.starts_with(spec))
            .collect();
        match matches.len() {
            1 => return Ok(matches[0].clone()),
            n if n > 1 => {
                let ids: Vec<&str> = matches.iter().map(|peer| peer.id.as_str()).collect();
                return Err(format!(
                    "`{spec}` matches {n} live sessions: {}",
                    ids.join(", ")
                ));
            }
            _ => {}
        }
    } else {
        // `latest` is the newest session on disk and only that one (same
        // spelling as `ctl`): it resolves to nothing if it has ended.
        let newest = crate::paths::session_candidates("latest")
            .map_err(|error| format!("no running session matches `latest` ({error})"))?;
        return peers
            .iter()
            .find(|peer| newest.contains(&peer.id))
            .cloned()
            .ok_or_else(|| "no running session matches `latest` (it may have ended)".into());
    }
    // 2. A name from the names registry (`kelir run --name`, `ls rename`).
    if crate::features::names::validate(spec).is_ok()
        && let Ok(Some(entry)) = crate::features::names::read(spec)
    {
        return peers
            .iter()
            .find(|peer| peer.id == entry.session)
            .cloned()
            .ok_or_else(|| format!("named session `{spec}` ({}) is not running", entry.session));
    }
    // 3. A Herdr pane: its address directly, or a terminal name `hc ls` knows.
    if let Some(peer) = peers.iter().find(|peer| peer.pane.as_deref() == Some(spec)) {
        return Ok(peer.clone());
    }
    let panes = herdr_panes();
    let wanted = panes
        .iter()
        .find(|(address, info)| address.as_str() == spec || info.name.as_deref() == Some(spec))
        .map(|(address, _)| address.clone());
    if let Some(address) = wanted {
        if let Some(peer) = peers
            .iter()
            .find(|peer| peer.pane.as_deref() == Some(address.as_str()))
        {
            return Ok(peer.clone());
        }
        return Err(format!(
            "Herdr terminal `{spec}` ({address}) is not a running kelir session"
        ));
    }
    Err(format!(
        "no running kelir session matches `{spec}` (try `kelir peer ls`)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_message_names_its_sender_and_the_reply_command() {
        let body = compose_message("ping", Some("ses_abc"), None);
        assert_eq!(
            body,
            "[peer message from ses_abc]\nping\n\nreply with: kelir peer send ses_abc \"<your reply>\""
        );
        let named = compose_message("ping", Some("ses_abc"), Some("reviewer"));
        assert!(named.starts_with("[peer message from ses_abc \"reviewer\"]\nping\n"));
        assert_eq!(compose_message("ping", None, None), "[peer message]\nping");
    }

    #[test]
    fn pane_json_is_parsed_and_missing_fields_stay_absent() {
        let panes = parse_panes(
            r#"{"machines":[],"terminals":[
                {"address":"t2yk","name":"kelir-peer-b","where":"telegram - adhikasp / Test"},
                {"address":"t9","agent":"bash"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(panes["t2yk"].name.as_deref(), Some("kelir-peer-b"));
        assert_eq!(
            panes["t2yk"].place.as_deref(),
            Some("telegram - adhikasp / Test")
        );
        assert_eq!(panes["t9"], PaneInfo::default());
        assert!(parse_panes("not json").is_err());
    }

    #[tokio::test]
    async fn target_resolution_prefers_an_id_and_reads_a_pane_address() {
        let make = |id: &str, pane: &str| Peer {
            id: id.into(),
            me: false,
            state: "idle".into(),
            kind: "session".into(),
            task: "T".into(),
            cwd: None,
            title: None,
            name: None,
            pane: Some(pane.into()),
        };
        let peers = vec![make("ses_aa11", "t2yk"), make("ses_aa22", "t2yj")];
        assert_eq!(
            resolve_target("ses_aa11", &peers).await.unwrap().id,
            "ses_aa11"
        );
        assert_eq!(resolve_target("t2yj", &peers).await.unwrap().id, "ses_aa22");
        let ambiguous = resolve_target("ses_aa", &peers).await.unwrap_err();
        assert!(ambiguous.contains("matches 2 live sessions"), "{ambiguous}");
        let missing = resolve_target("ses_ff", &peers).await.unwrap_err();
        assert!(missing.contains("no running"), "{missing}");
    }
}
