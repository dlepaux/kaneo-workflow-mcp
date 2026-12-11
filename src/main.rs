//! stdio entry point. The instance comes from the environment, so one binary
//! serves any number of Kaneo instances with the env each MCP entry sets.

use std::process::ExitCode;

use kaneo_workflow_mcp::{
    api::KaneoClient,
    goals, ops,
    server::KaneoServer,
    writer::{PlaceReady, Writer},
};
use rmcp::{ServiceExt, transport::stdio};

fn env(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => Ok(v),
        _ => Err(format!("{name} is not set")),
    }
}

const HELP: &str = concat!(
    env!("CARGO_PKG_NAME"),
    " ",
    env!("CARGO_PKG_VERSION"),
    "\n",
    env!("CARGO_PKG_DESCRIPTION"),
    "\n\n",
    "Speaks MCP over stdio; an MCP client starts it. Configuration is the environment:\n",
    "  KANEO_API_URL         the Kaneo instance, like https://kaneo.example.com (required)\n",
    "  KANEO_API_KEY         an API key of that instance (required)\n",
    "  KANEO_OPERATOR_USER   the operator's Kaneo user id: under any other key's user, a READY\n",
    "                        and a DECISION crediting the operator without a quote are refused\n",
    "  KANEO_MAY_PLACE_READY 1 or true: this server may move or file a card into a Ready column\n",
    "                        under any key; a READY comment and the ready label stay refused\n",
    "  KANEO_AGENT, KANEO_SESSION, KANEO_CARD, KANEO_PRESENCE_DIR\n",
    "                        where each comment's stamp line gets its agent, session and card\n",
    "\n",
    "Commands:\n",
    "  whoami                          print the key's user, `<id>\\t<name>`\n",
    "  unserved <SLUG>...              print the in-progress cards of those boards that serve\n",
    "                                  no epic in progress, one `<ticket>\\t<problem>` line each\n",
    "  clear-dates <SLUG> [--dry-run]  clear start and due on every card of that board, Backlog\n",
    "                                  and archived included; prints the count and the tickets\n",
    "\n",
    "Options:\n",
    "  -V, --version  print the version\n",
    "  -h, --help     print this help\n",
);

#[tokio::main]
async fn main() -> ExitCode {
    // An installer probes the binary with --version before trusting it.
    match std::env::args().nth(1).as_deref() {
        Some("--version" | "-V") => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("--help" | "-h") => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Some("whoami") => return report(whoami().await),
        Some("unserved") => {
            let boards: Vec<String> = std::env::args().skip(2).collect();
            return report(unserved(&boards).await);
        }
        Some("clear-dates") => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            return match clear_dates_args(&rest) {
                Ok((slug, dry_run)) => report(clear_dates(slug, dry_run).await),
                Err(e) => {
                    eprintln!("{}: {e}; see --help", env!("CARGO_PKG_NAME"));
                    ExitCode::from(2)
                }
            };
        }
        Some(other) => {
            eprintln!(
                "{}: unknown argument {other:?}; see --help",
                env!("CARGO_PKG_NAME")
            );
            return ExitCode::from(2);
        }
        None => {}
    }
    report(run().await)
}

fn report(outcome: Result<(), String>) -> ExitCode {
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // stdout carries the protocol; diagnostics go to stderr only.
            eprintln!("{}: {e}", env!("CARGO_PKG_NAME"));
            ExitCode::FAILURE
        }
    }
}

fn client() -> Result<KaneoClient, String> {
    KaneoClient::new(&env("KANEO_API_URL")?, env("KANEO_API_KEY")?).map_err(|e| e.to_string())
}

/// The id to put in KANEO_OPERATOR_USER, when run with the operator's key.
async fn whoami() -> Result<(), String> {
    let me = client()?.me().await.map_err(|e| e.to_string())?;
    println!("{}\t{}", me.id, me.name);
    Ok(())
}

/// Says once, on stderr, what the operator check will do: without an
/// operator it restricts nothing. A failed read is not fatal; the first write
/// that needs it reads again.
async fn operator_check(api: &KaneoClient) {
    let name = env!("CARGO_PKG_NAME");
    let Some(w) = api.writer() else { return };
    if let PlaceReady::Unknown(value) = w.place_ready() {
        eprintln!(
            "{name}: warning: KANEO_MAY_PLACE_READY is {value:?}, not 1 or true, so a move into Ready stays refused"
        );
    }
    let Some(operator) = w.operator() else {
        eprintln!(
            "{name}: warning: KANEO_OPERATOR_USER is not set, so nothing is restricted: any key may write a READY"
        );
        return;
    };
    match api.me().await {
        Ok(me) if w.set_key_user(&me.id) == operator => {
            eprintln!("{name}: the key is the operator's: nothing is restricted");
        }
        Ok(_) if w.place_ready().allowed() => eprintln!(
            "{name}: the key is not the operator's: a READY comment or label, and a DECISION crediting the operator without a quote, are refused; a move into Ready is allowed (KANEO_MAY_PLACE_READY)"
        ),
        Ok(_) => eprintln!(
            "{name}: the key is not the operator's: a READY, and a DECISION crediting the operator without a quote, are refused"
        ),
        Err(e) => {
            eprintln!(
                "{name}: warning: could not read the key's user ({e}); the first guarded write reads it again"
            );
            // The flag answers a move into Ready before the key's user is
            // read, so the read failing does not close it.
            if w.place_ready().allowed() {
                eprintln!(
                    "{name}: a move into Ready is allowed under any key (KANEO_MAY_PLACE_READY)"
                );
            }
        }
    }
}

/// The hook's check: the same walk and bounds as the tools, run once.
async fn unserved(boards: &[String]) -> Result<(), String> {
    if boards.is_empty() {
        return Err("unserved needs at least one board slug".to_owned());
    }
    let api = client()?;
    let lines = goals::unserved(&api, boards)
        .await
        .map_err(|e| e.to_string())?;
    if !lines.is_empty() {
        println!("{lines}");
    }
    Ok(())
}

/// One board slug and an optional `--dry-run`, in either order; anything
/// else is refused before the first request.
fn clear_dates_args(args: &[String]) -> Result<(&str, bool), String> {
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let rest: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "--dry-run")
        .collect();
    match rest.as_slice() {
        [slug] if !slug.starts_with('-') && !slug.trim().is_empty() => Ok((slug, dry_run)),
        _ => Err("clear-dates takes one board slug and an optional --dry-run".to_owned()),
    }
}

/// The 2.0 migration: cards keep no dates, so the ones a board still has go.
async fn clear_dates(slug: &str, dry_run: bool) -> Result<(), String> {
    let api = client()?;
    let done = ops::clear_dates(&api, slug, dry_run)
        .await
        .map_err(|e| e.to_string())?;
    println!("{done}");
    Ok(())
}

async fn run() -> Result<(), String> {
    let api = client()?.with_writer(Writer::from_env());
    operator_check(&api).await;
    let service = KaneoServer::new(api)
        .serve(stdio())
        .await
        .map_err(|e| format!("MCP handshake failed: {e}"))?;
    service.waiting().await.map_err(|e| e.to_string())?;
    Ok(())
}
