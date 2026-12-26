//! `kelir run`, `kelir child-host` and `kelir view`: words on a command line, turned into a
//! session or into one request to a running one.

use std::path::PathBuf;

use serde_json::json;

use crate::cli::args::{CommonArgs, RunArgs, ViewArgs};
use crate::core::session::{Common, Options, start};
use crate::features::names::Target;
use crate::ipc::{self, Request};

impl From<CommonArgs> for Common {
    fn from(args: CommonArgs) -> Self {
        Self {
            model: args.model,
            provider: args.provider,
            cwd: args.cwd,
            config: args.config,
            max_steps: args.max_steps,
        }
    }
}

pub async fn run(args: RunArgs) -> u8 {
    // `--child` starts the task as a child of the session this tool call runs in. Outside any
    // session it is just a run (and `--background` has nothing to wake).
    if args.child {
        if crate::envs::var_os("KELIR_SOCK").is_some() {
            return crate::cli::children::run(args).await;
        }
        if args.background {
            eprintln!(
                "kelir: --background needs a session to wake (KELIR_SOCK is not set); \
                 use `kelir bg run` for a detached job"
            );
            return 2;
        }
    }
    if args.single_flight || args.timeout.is_some() || args.fresh {
        return crate::cli::named_run::run(args).await;
    }
    let mut resume = args.resume;
    let mut id = None;
    if let Some(name) = &args.name {
        match crate::features::names::resolve_for_run(name) {
            Ok(Target::Resume(bound)) => resume = Some(bound),
            Ok(Target::New(bound)) => id = Some(bound),
            Err(message) => {
                eprintln!("kelir: {message}");
                return 1;
            }
        }
    }
    start(Options {
        json: args.json,
        ask: args.ask,
        keep: args.keep,
        common: args.common.into(),
        task: args.task,
        resume,
        id,
        ..Options::default()
    })
    .await
}

/// `kelir child-host`: a child session's process.
pub async fn child_host() -> u8 {
    let handoff = match crate::features::children::read_handoff() {
        Ok(handoff) => handoff,
        Err(message) => {
            eprintln!("kelir: {message}");
            return 2;
        }
    };
    start(Options {
        // The parent wants the answer on stdout, nothing else.
        ask: true,
        common: Common {
            model: handoff.model.clone(),
            provider: handoff.provider.clone(),
            cwd: Some(PathBuf::from(&handoff.cwd)),
            ..Common::default()
        },
        task: vec![handoff.task.clone()],
        child: Some(handoff),
        ..Options::default()
    })
    .await
}

/// `kelir view <path>`: queue an image for the model's next message.
pub async fn view(args: ViewArgs) -> u8 {
    let Some(address) =
        crate::envs::var_os("KELIR_SOCK").map(|value| value.to_string_lossy().into_owned())
    else {
        eprintln!("kelir: view: no session: run it from a kelir tool call (KELIR_SOCK is not set)");
        return 1;
    };
    let request = Request::new("view", json!({"path": args.path}), "tool");
    let response = match ipc::request_value(&address, &request).await {
        Ok(response) => response,
        Err(error) => {
            eprintln!("kelir: view: cannot reach the session: {error}");
            return 1;
        }
    };
    if response.ok {
        println!("image queued: appears in your next message");
        return 0;
    }
    let message = response
        .error
        .unwrap_or_else(|| "the session refused the image".into());
    eprintln!("kelir: {message}");
    1
}
