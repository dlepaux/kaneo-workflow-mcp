//! Who writes through this server. Kaneo credits every write to the API key's
//! owner, and one key may serve many agents, so each comment the server writes
//! ends with a stamp line naming the agent, its session and the card it holds.
//!
//! Each field is resolved on every write, first source that answers wins:
//!
//! - agent: `KANEO_AGENT`, then the presence state;
//! - session: `KANEO_SESSION`, then the presence state;
//! - card: the card this process last started for its own agent (a
//!   `start_card` whose `session` is the agent's name) in the same session,
//!   until this process pauses or closes it; then the presence state; then
//!   `KANEO_CARD`, which was set when the session began and goes stale first;
//! - else `unknown`. A value is never guessed, and the write always goes
//!   through.
//!
//! The presence state in `KANEO_PRESENCE_DIR` is read fresh at each write: an
//! interactive client starts this server before its session has a name, so
//! only a file it keeps current can fill what the environment leaves out.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

/// The stamp line's fixed start. It is the comment's last line, after a blank
/// line, so a Markdown view shows it as a line of its own.
pub const STAMP_PREFIX: &str = "Stamp: ";
pub const UNKNOWN: &str = "unknown";
/// A stamp value is one token, bounded, so the line stays short and parses.
const MAX_VALUE_CHARS: usize = 80;
/// A pid file holds one session id; a state file is a small JSON object.
const MAX_PID_FILE_BYTES: u64 = 256;
const MAX_STATE_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    pub agent: String,
    pub session: String,
    pub card: String,
}

impl Stamp {
    pub fn line(&self) -> String {
        format!(
            "{STAMP_PREFIX}agent={} session={} card={}",
            self.agent, self.session, self.card
        )
    }
}

/// One token: whitespace becomes `_`, control characters go, and the value is
/// bounded. `None` when nothing is left.
fn token(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .take(MAX_VALUE_CHARS)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// The placeholder for a value nobody gave: never an agent's name.
fn is_unknown(value: &str) -> bool {
    value.eq_ignore_ascii_case(UNKNOWN)
}

/// Reads a stamp line, or `None` for any other line.
fn parse_line(line: &str) -> Option<Stamp> {
    let rest = line.trim().strip_prefix(STAMP_PREFIX)?;
    let mut parts = rest.split(' ');
    let mut field = |key: &str| {
        parts
            .next()
            .and_then(|p| p.strip_prefix(key))
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let stamp = Stamp {
        agent: field("agent=")?,
        session: field("session=")?,
        card: field("card=")?,
    };
    parts.next().is_none().then_some(stamp)
}

/// A comment's text and its stamp, when its last line is one. Only the last
/// line counts, so a stamp quoted inside a comment is text.
pub fn split(content: &str) -> (&str, Option<Stamp>) {
    let trimmed = content.trim_end();
    let (body, last) = trimmed.rsplit_once('\n').unwrap_or(("", trimmed));
    match parse_line(last) {
        Some(stamp) => (body.trim_end(), Some(stamp)),
        None => (trimmed, None),
    }
}

/// The text with any stamp it already ends with replaced by this one. An edit
/// that copies a stamped comment back therefore carries one stamp, the
/// editor's.
pub fn stamped(text: &str, stamp: &Stamp) -> String {
    let (body, _) = split(text);
    format!("{body}\n\n{}", stamp.line())
}

// The presence state's own patterns, so a value it would refuse is refused
// here too, and a session id is safe as a file name before it becomes one.

fn valid_session(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_agent(s: &str) -> bool {
    let mut bytes = s.bytes();
    (1..=64).contains(&s.len())
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_ticket(s: &str) -> bool {
    let Some((slug, number)) = s.split_once('-') else {
        return false;
    };
    (1..=16).contains(&slug.len())
        && slug.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && slug.bytes().all(|b| b.is_ascii_alphanumeric())
        && (1..=9).contains(&number.len())
        && !number.starts_with('0')
        && number.bytes().all(|b| b.is_ascii_digit())
}

/// What the presence state says, each field already checked.
#[derive(Debug, Default, PartialEq, Eq)]
struct Presence {
    agent: Option<String>,
    session: Option<String>,
    card: Option<String>,
}

/// A file inside `dir`, read only when it stays inside it once links resolve
/// and is no larger than `max` bytes.
fn read_inside(dir: &Path, name: &Path, max: u64) -> Result<String, String> {
    let root = dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = root
        .join(name)
        .canonicalize()
        .map_err(|_| format!("no file {}", name.display()))?;
    if !path.starts_with(&root) {
        return Err(format!("{} leads outside the directory", name.display()));
    }
    let mut text = String::new();
    File::open(&path)
        .and_then(|f| f.take(max + 1).read_to_string(&mut text))
        .map_err(|e| format!("{}: {e}", name.display()))?;
    if text.len() as u64 > max {
        return Err(format!("{} is over {max} bytes", name.display()));
    }
    Ok(text)
}

/// The session the presence state gives this server's parent process, and
/// that session's agent and card. A card the session let go (`state` is
/// `left`) is no card.
fn read_presence(dir: &Path, parent_pid: u32) -> Result<Presence, String> {
    let pid_file = PathBuf::from("pid").join(parent_pid.to_string());
    let session = read_inside(dir, &pid_file, MAX_PID_FILE_BYTES)?
        .trim()
        .to_owned();
    if !valid_session(&session) {
        return Err(format!("pid file {} holds no session id", parent_pid));
    }
    let raw = read_inside(
        dir,
        Path::new(&format!("{session}.json")),
        MAX_STATE_FILE_BYTES,
    )?;
    let state: Value = serde_json::from_str(&raw).map_err(|e| format!("{session}.json: {e}"))?;
    let field = |key: &str| state.get(key).and_then(Value::as_str);
    if !state.is_object() || field("session") != Some(session.as_str()) {
        return Err(format!("{session}.json is not that session's state"));
    }
    let left = field("state") == Some("left");
    Ok(Presence {
        agent: field("agent").filter(|a| valid_agent(a)).map(str::to_owned),
        card: field("card")
            .filter(|c| !left && valid_ticket(c))
            .map(str::to_owned),
        session: Some(session),
    })
}

/// Where the writer's values come from. `Writer::from_env` fills it from the
/// process; tests fill it by hand.
#[derive(Debug, Default)]
pub struct Sources<'a> {
    pub agent: Option<&'a str>,
    pub session: Option<&'a str>,
    pub card: Option<&'a str>,
    /// The operator's Kaneo user id.
    pub operator: Option<&'a str>,
    /// `KANEO_MAY_PLACE_READY`, as set.
    pub may_place_ready: Option<&'a str>,
    pub presence_dir: Option<&'a Path>,
    /// The pid whose session the presence state names: the MCP client's.
    pub parent_pid: u32,
}

/// Whether this server may place a card in a Ready column under a key that
/// is not the operator's (`KANEO_MAY_PLACE_READY`). It is meant for the one
/// server the operator gives their go through, so every other server sharing
/// the agents' key keeps the refusal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PlaceReady {
    /// Unset or blank: a move into Ready is the operator's alone.
    #[default]
    Refused,
    /// `1` or `true`.
    Allowed,
    /// Any other value. It is refused like unset, so a typo never opens the
    /// guard, and the startup line names it.
    Unknown(String),
}

impl PlaceReady {
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            None | Some("") => Self::Refused,
            Some("1" | "true") => Self::Allowed,
            Some(other) => Self::Unknown(other.to_owned()),
        }
    }

    pub fn allowed(&self) -> bool {
        *self == Self::Allowed
    }
}

/// The session writing through this server, and the operator check's state.
#[derive(Debug, Default)]
pub struct Writer {
    agent: Option<String>,
    session: Option<String>,
    card: Option<String>,
    presence_dir: Option<PathBuf>,
    parent_pid: u32,
    /// The card this process last started for its own agent, until it
    /// pauses or closes it. In memory only.
    held: Mutex<Option<Stamp>>,
    /// Reads of the presence state that fell through to the next source.
    fallbacks: AtomicU64,
    operator: Option<String>,
    place_ready: PlaceReady,
    /// The id of the user the API key belongs to, read once.
    key_user: OnceLock<String>,
}

impl Writer {
    pub fn new(s: &Sources<'_>) -> Self {
        // Empty, blank or the placeholder itself is unset: a pooled MCP host
        // clears these, since one value would be wrong for most of its sessions.
        let present = |v: Option<&str>| v.and_then(token).filter(|v| !is_unknown(v));
        Self {
            agent: present(s.agent),
            session: present(s.session),
            card: present(s.card),
            presence_dir: s
                .presence_dir
                .filter(|d| !d.as_os_str().is_empty())
                .map(Path::to_path_buf),
            parent_pid: s.parent_pid,
            held: Mutex::new(None),
            fallbacks: AtomicU64::new(0),
            operator: s
                .operator
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            place_ready: PlaceReady::parse(s.may_place_ready),
            key_user: OnceLock::new(),
        }
    }

    /// `KANEO_AGENT`, `KANEO_SESSION`, `KANEO_CARD`, `KANEO_OPERATOR_USER`,
    /// `KANEO_MAY_PLACE_READY` and `KANEO_PRESENCE_DIR`, and the parent
    /// process: the MCP client.
    pub fn from_env() -> Self {
        let var = |name| std::env::var(name).ok();
        let dir = var("KANEO_PRESENCE_DIR");
        Self::new(&Sources {
            agent: var("KANEO_AGENT").as_deref(),
            session: var("KANEO_SESSION").as_deref(),
            card: var("KANEO_CARD").as_deref(),
            operator: var("KANEO_OPERATOR_USER").as_deref(),
            may_place_ready: var("KANEO_MAY_PLACE_READY").as_deref(),
            presence_dir: dir.as_deref().map(Path::new),
            parent_pid: std::os::unix::process::parent_id(),
        })
    }

    /// The presence state, or nothing. A failed read never stops a write: it
    /// is counted and logged, and the next source answers.
    fn presence(&self) -> Presence {
        let Some(dir) = &self.presence_dir else {
            return Presence::default();
        };
        read_presence(dir, self.parent_pid).unwrap_or_else(|why| {
            let n = self.fallbacks.fetch_add(1, Ordering::Relaxed) + 1;
            // stdout carries the protocol; diagnostics go to stderr only.
            eprintln!("kaneo-workflow-mcp: presence fallback {n}: {why}");
            Presence::default()
        })
    }

    pub fn fallbacks(&self) -> u64 {
        self.fallbacks.load(Ordering::Relaxed)
    }

    /// The held card, when the agent and session writing now are the ones
    /// that started it: one process may serve several sessions in turn.
    fn held(&self, agent: Option<&str>, session: &str) -> Option<String> {
        let agent = agent?;
        // A poisoned lock only means a panic elsewhere; the value is still whole.
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.as_ref()
            .filter(|h| h.session == session && h.agent.eq_ignore_ascii_case(agent))
            .map(|h| h.card.clone())
    }

    /// The stamp for a write now.
    pub fn stamp(&self) -> Stamp {
        self.resolve(None).0
    }

    /// The stamp for a START, and whether the start is this agent's own: a
    /// Commander starting a card for its Runner passes the Runner's name, and
    /// that card is not the Commander's. An own START is stamped with the card
    /// it starts, which this process holds once the START is written.
    pub fn start_stamp(&self, session_arg: &str, ticket: &str) -> (Stamp, bool) {
        self.resolve(Some((session_arg, ticket)))
    }

    fn resolve(&self, start: Option<(&str, &str)>) -> (Stamp, bool) {
        let p = self.presence();
        // The environment names who this process is; presence fills only
        // what the environment leaves out.
        let agent = self.agent.clone().or(p.agent).filter(|a| !is_unknown(a));
        let session = self
            .session
            .clone()
            .or(p.session)
            .unwrap_or_else(|| UNKNOWN.to_owned());
        let own = match (start, &agent) {
            (Some((arg, _)), Some(agent)) => arg.trim().eq_ignore_ascii_case(agent),
            _ => false,
        };
        // The card is the one thing that moves during a session: this
        // process's own start is the newest word on it, then presence, and
        // the environment, set when the session began, comes last.
        let card = match start {
            Some((_, ticket)) if own => Some(ticket.to_owned()),
            _ => self
                .held(agent.as_deref(), &session)
                .or(p.card)
                .or_else(|| self.card.clone()),
        };
        let stamp = Stamp {
            agent: agent.unwrap_or_else(|| UNKNOWN.to_owned()),
            session,
            card: card.unwrap_or_else(|| UNKNOWN.to_owned()),
        };
        (stamp, own)
    }

    /// Records an own START, under the agent and session that wrote it.
    pub fn hold(&self, stamp: &Stamp) {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = Some(stamp.clone());
    }

    /// Ends the hold when `ticket` is the held card.
    pub fn release(&self, ticket: &str) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if held.as_ref().is_some_and(|h| h.card == ticket) {
            *held = None;
        }
    }

    pub fn operator(&self) -> Option<&str> {
        self.operator.as_deref()
    }

    pub fn place_ready(&self) -> &PlaceReady {
        &self.place_ready
    }

    pub fn key_user(&self) -> Option<&str> {
        self.key_user.get().map(String::as_str)
    }

    /// Records the key's user id. A read that raced the first finds the same
    /// id, so the first one kept is as good as any.
    pub fn set_key_user(&self, id: &str) -> &str {
        self.key_user.get_or_init(|| id.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU32;

    const PPID: u32 = 4242;

    /// A fresh directory per test, under the system's temp directory.
    fn temp_dir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kwm-presence-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("pid")).unwrap();
        dir
    }

    fn presence_writer(dir: &Path, env_agent: Option<&str>, env_card: Option<&str>) -> Writer {
        Writer::new(&Sources {
            agent: env_agent,
            card: env_card,
            presence_dir: Some(dir),
            parent_pid: PPID,
            ..Sources::default()
        })
    }

    fn env_writer(agent: Option<&str>, card: Option<&str>) -> Writer {
        Writer::new(&Sources {
            agent,
            session: Some("s-1"),
            card,
            ..Sources::default()
        })
    }

    #[test]
    fn the_stamp_line_has_a_fixed_form_and_parses_back() {
        let stamp = Stamp {
            agent: "RUNNER-WEB-7".into(),
            session: "0f3c-9a".into(),
            card: "WEB-7".into(),
        };
        assert_eq!(
            stamp.line(),
            "Stamp: agent=RUNNER-WEB-7 session=0f3c-9a card=WEB-7"
        );
        let text = stamped("Progress: tests written", &stamp);
        assert_eq!(
            text,
            "Progress: tests written\n\nStamp: agent=RUNNER-WEB-7 session=0f3c-9a card=WEB-7"
        );
        assert_eq!(split(&text), ("Progress: tests written", Some(stamp)));
    }

    #[test]
    fn only_a_well_formed_last_line_is_a_stamp() {
        for text in [
            "plain",
            "Stamp: agent=a session=b",
            "Stamp: agent=a session=b card=c extra",
            "Stamp: agent= session=b card=c",
            "Stamp: agent=a session=b card=c\nthen more",
            "Stamp: card=c session=b agent=a",
        ] {
            assert_eq!(split(text), (text, None), "{text}");
        }
        assert_eq!(split("Stamp: agent=a session=b card=c").0, "");
    }

    #[test]
    fn restamping_replaces_the_old_stamp_instead_of_adding_one() {
        let old = Stamp {
            agent: "A".into(),
            session: "1".into(),
            card: "WEB-1".into(),
        };
        let new = Stamp {
            agent: "B".into(),
            ..old.clone()
        };
        let twice = stamped(&stamped("text", &old), &new);
        assert_eq!(twice, "text\n\nStamp: agent=B session=1 card=WEB-1");
    }

    #[test]
    fn missing_values_are_unknown_and_values_stay_one_token() {
        let w = Writer::new(&Sources {
            session: Some("  "),
            ..Sources::default()
        });
        assert_eq!(
            w.stamp().line(),
            "Stamp: agent=unknown session=unknown card=unknown"
        );
        let w = Writer::new(&Sources {
            agent: Some("Runner one\t"),
            session: Some("s\u{7}2"),
            card: Some(" WEB-3 "),
            ..Sources::default()
        });
        assert_eq!(
            w.stamp().line(),
            "Stamp: agent=Runner_one session=s2 card=WEB-3"
        );
        assert_eq!(token(&"x".repeat(200)).unwrap().len(), MAX_VALUE_CHARS);
    }

    #[test]
    fn an_own_start_is_held_until_this_process_pauses_or_closes_it() {
        let w = env_writer(Some("COMMANDER"), None);
        assert_eq!(w.stamp().card, UNKNOWN);
        let (stamp, own) = w.start_stamp(" commander ", "WEB-2");
        assert!(own);
        assert_eq!(stamp.card, "WEB-2");
        w.hold(&stamp);
        assert_eq!(w.stamp().card, "WEB-2");
        // A pause of another card changes nothing; a pause or close of this one ends it.
        w.release("WEB-5");
        assert_eq!(w.stamp().card, "WEB-2");
        w.release("WEB-2");
        assert_eq!(w.stamp().card, UNKNOWN);
    }

    #[test]
    fn a_start_for_another_session_is_not_this_agents_card() {
        let w = env_writer(Some("COMMANDER"), None);
        let (stamp, own) = w.start_stamp("RUNNER-WEB-7", "WEB-7");
        assert!(!own);
        assert_eq!(stamp.card, UNKNOWN);
        assert_eq!(stamp.agent, "COMMANDER");
        // Without an agent name no start is ever this process's own.
        assert!(!env_writer(None, None).start_stamp(UNKNOWN, "WEB-7").1);
    }

    #[test]
    fn an_empty_or_placeholder_value_is_unset_and_never_owns_a_start() {
        for blank in ["", "  ", "unknown", "UNKNOWN"] {
            let w = Writer::new(&Sources {
                agent: Some(blank),
                session: Some(blank),
                card: Some(blank),
                ..Sources::default()
            });
            assert_eq!(
                w.stamp().line(),
                "Stamp: agent=unknown session=unknown card=unknown",
                "{blank:?}"
            );
            // With the agent unknown, no start is this process's own.
            for arg in [blank, "unknown", "RUNNER-WEB-7"] {
                let (stamp, own) = w.start_stamp(arg, "WEB-7");
                assert!(!own, "{blank:?} {arg:?}");
                assert_eq!(stamp.card, UNKNOWN);
            }
        }
    }

    #[test]
    fn a_fresh_start_outranks_a_stale_card_in_the_environment() {
        let w = env_writer(Some("RUNNER-WEB-1"), Some("WEB-1"));
        // Without a start, the card comes from the environment.
        assert_eq!(w.stamp().card, "WEB-1");
        let (stamp, own) = w.start_stamp("RUNNER-WEB-1", "WEB-9");
        assert!(own);
        w.hold(&stamp);
        assert_eq!(w.stamp().card, "WEB-9");
        w.release("WEB-9");
        assert_eq!(w.stamp().card, "WEB-1");
    }

    #[test]
    fn presence_fills_what_the_environment_leaves_out() {
        let dir = temp_dir();
        fs::write(dir.join("pid").join(PPID.to_string()), "sess-1\n").unwrap();
        fs::write(
            dir.join("sess-1.json"),
            r#"{"agent":"WEB-COMMANDER","named":"role","session":"sess-1","card":"WEB-5","state":"working","pid":4242}"#,
        )
        .unwrap();
        // Agent: the environment, then presence.
        let w = presence_writer(&dir, Some("ENV-AGENT"), Some("WEB-1"));
        assert_eq!(w.stamp().agent, "ENV-AGENT");
        assert_eq!(
            presence_writer(&dir, None, None).stamp().agent,
            "WEB-COMMANDER"
        );
        // Session: the environment, then presence.
        assert_eq!(w.stamp().session, "sess-1");
        let with_session = Writer::new(&Sources {
            session: Some("env-sess"),
            presence_dir: Some(&dir),
            parent_pid: PPID,
            ..Sources::default()
        });
        assert_eq!(with_session.stamp().session, "env-sess");
        // Card: an own start, then presence, then the environment.
        assert_eq!(w.stamp().card, "WEB-5");
        let (stamp, _) = w.start_stamp("ENV-AGENT", "WEB-9");
        w.hold(&stamp);
        assert_eq!(w.stamp().card, "WEB-9");
        w.release("WEB-9");
        assert_eq!(w.stamp().card, "WEB-5");
        // A card the session let go is no card: the environment's answers.
        fs::write(
            dir.join("sess-1.json"),
            r#"{"agent":"WEB-COMMANDER","session":"sess-1","card":"WEB-5","state":"left"}"#,
        )
        .unwrap();
        assert_eq!(w.stamp().card, "WEB-1");
        assert_eq!(w.fallbacks(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_or_malformed_presence_state_falls_back_to_the_environment() {
        let dir = temp_dir();
        let w = presence_writer(&dir, Some("ENV-AGENT"), Some("WEB-1"));
        let env = "Stamp: agent=ENV-AGENT session=unknown card=WEB-1";
        // No pid file.
        assert_eq!(w.stamp().line(), env);
        let pid = dir.join("pid").join(PPID.to_string());
        // A pid file, no state file.
        fs::write(&pid, "sess-2").unwrap();
        assert_eq!(w.stamp().line(), env);
        // Not JSON, then another session's state, then an oversized one.
        for body in [
            "{not json".to_owned(),
            r#"{"agent":"X","session":"other","card":"WEB-1"}"#.to_owned(),
            format!(r#"{{"session":"sess-2","pad":"{}"}}"#, "x".repeat(70_000)),
        ] {
            fs::write(dir.join("sess-2.json"), body).unwrap();
            assert_eq!(w.stamp().line(), env);
        }
        // Fields presence would refuse are dropped one by one.
        fs::write(
            dir.join("sess-2.json"),
            r#"{"agent":"-bad name","session":"sess-2","card":"not a ticket"}"#,
        )
        .unwrap();
        assert_eq!(
            w.stamp().line(),
            "Stamp: agent=ENV-AGENT session=sess-2 card=WEB-1"
        );
        assert_eq!(w.fallbacks(), 5);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pooled_process_holds_a_card_only_for_the_agent_that_started_it() {
        let dir = temp_dir();
        let pid = dir.join("pid").join(PPID.to_string());
        let serve = |agent: &str| {
            fs::write(&pid, "sess-1").unwrap();
            fs::write(
                dir.join("sess-1.json"),
                format!(r#"{{"agent":"{agent}","session":"sess-1","state":"working"}}"#),
            )
            .unwrap();
        };
        // No environment: the host serves several sessions from one process.
        let w = presence_writer(&dir, None, None);
        serve("RUNNER-WEB-1");
        let (stamp, own) = w.start_stamp("RUNNER-WEB-1", "WEB-1");
        assert!(own);
        w.hold(&stamp);
        assert_eq!(w.stamp().card, "WEB-1");
        // Another agent under the same session id does not inherit the card.
        serve("RUNNER-WEB-2");
        assert_eq!(w.stamp().card, UNKNOWN);
        // Nor does a write whose agent nobody names.
        fs::remove_file(&pid).unwrap();
        assert_eq!(
            w.stamp().line(),
            "Stamp: agent=unknown session=unknown card=unknown"
        );
        // A presence file naming the placeholder as its agent names no one.
        serve("unknown");
        assert!(!w.start_stamp("unknown", "WEB-3").1);
        serve("RUNNER-WEB-1");
        assert_eq!(w.stamp().card, "WEB-1");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_session_id_never_leads_outside_the_directory() {
        let dir = temp_dir();
        let outside = dir.with_extension("outside.json");
        fs::write(
            &outside,
            r#"{"agent":"EVIL","session":"linked","card":"WEB-1"}"#,
        )
        .unwrap();
        // No environment values, so a read that escaped would show.
        let w = presence_writer(&dir, None, None);
        let pid = dir.join("pid").join(PPID.to_string());
        for id in ["../kwm-escape", "/etc/passwd", "a/b", "..", "x y"] {
            fs::write(&pid, id).unwrap();
            assert_eq!(w.stamp().agent, UNKNOWN, "{id}");
        }
        // A link out of the directory is refused too.
        fs::write(&pid, "linked").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("linked.json")).unwrap();
        assert_eq!(w.stamp().agent, UNKNOWN);
        assert_eq!(w.fallbacks(), 6);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_file(&outside).unwrap();
    }

    #[test]
    fn presence_patterns_match_the_presence_state() {
        assert!(valid_session("a1_B-2"));
        assert!(!valid_session(""));
        assert!(!valid_session(&"a".repeat(65)));
        assert!(valid_agent("RUNNER-WEB-19"));
        assert!(valid_agent("agent-1.ws"));
        assert!(!valid_agent("-x"));
        assert!(valid_ticket("WEB-1004"));
        for bad in ["WEB-0", "1A-2", "WEB", "WEB-01", "W_B-2", "WEB-1234567890"] {
            assert!(!valid_ticket(bad), "{bad}");
        }
    }

    #[test]
    fn the_operator_is_configured_or_not() {
        let blank = Writer::new(&Sources {
            operator: Some(" "),
            ..Sources::default()
        });
        assert_eq!(blank.operator(), None);
        let w = Writer::new(&Sources {
            operator: Some("user-op"),
            ..Sources::default()
        });
        assert_eq!(w.operator(), Some("user-op"));
        assert_eq!(w.key_user(), None);
        assert_eq!(w.set_key_user("user-a"), "user-a");
        assert_eq!(w.set_key_user("user-b"), "user-a");
    }

    #[test]
    fn only_1_or_true_lets_a_server_place_a_card_in_ready() {
        for (value, want) in [
            (None, PlaceReady::Refused),
            (Some(""), PlaceReady::Refused),
            (Some("  "), PlaceReady::Refused),
            (Some("1"), PlaceReady::Allowed),
            (Some("true"), PlaceReady::Allowed),
            (Some(" true\n"), PlaceReady::Allowed),
            (Some("0"), PlaceReady::Unknown("0".into())),
            (Some("false"), PlaceReady::Unknown("false".into())),
            (Some("yes"), PlaceReady::Unknown("yes".into())),
            (Some("TRUE"), PlaceReady::Unknown("TRUE".into())),
        ] {
            let w = Writer::new(&Sources {
                may_place_ready: value,
                ..Sources::default()
            });
            assert_eq!(*w.place_ready(), want, "{value:?}");
            assert_eq!(w.place_ready().allowed(), want == PlaceReady::Allowed);
        }
    }
}
