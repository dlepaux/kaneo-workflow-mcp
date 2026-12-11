# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows
[Semantic Versioning](https://semver.org) within the scope the README declares.

## [Unreleased]

## [3.1.0] - 2026-12-11

The operator's go can be a card placed in Ready by the one server they give it through,
while every other server sharing the agents' key keeps the 3.0.0 refusal.

### Added

- `KANEO_MAY_PLACE_READY`: set to `1` or `true`, the server lets a key that is not the
  operator's move or file a card into a Ready column. A READY comment, an edit that makes
  one, the `ready` label and a DECISION crediting the operator without a quote stay
  refused. Unset, blank or any other value keeps the refusal, and a value the server does
  not know is named in a startup warning. The startup line says when a move into Ready
  is allowed.

### Security

- serde_json 1.0.157, for RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659.

## [3.0.0] - 2026-12-02

Agents that share one API key are told apart, and the operator's calls stay the
operator's. Every comment now ends with a stamp line, which changes the record comment
formats the README declares public: a parser that reads a record to the end of the
comment now meets the stamp, hence the major release.

### Added

- A `Stamp: agent=<agent> session=<session> card=<card>` line ends every comment the
  server writes. The agent and the session come from `KANEO_AGENT` and `KANEO_SESSION`,
  then the presence state in `KANEO_PRESENCE_DIR`. The card comes from this process's own
  latest `start_card` until it pauses or closes it, then the presence state, then
  `KANEO_CARD`. A field none of them has is `unknown`, and an empty variable counts as
  unset. An own start counts only for the agent that wrote it, never an unknown one. `card_brief` names the stamped
  agent before the account.
- `KANEO_OPERATOR_USER`: under a key that is not the operator's, a READY (comment, edit,
  `ready` label, or a move or filing into a Ready column) is refused, and so is a
  DECISION that credits the operator without quoting them.
- `kaneo-workflow-mcp whoami` prints the key's user id and name.

### Known gaps

- Card edits (`edit_card`, `move_card`, labels, links) carry no stamp: Kaneo has nowhere
  to put one.

## [2.0.0] - 2026-12-02

Planning moves from sprints and dates to one goal per board: the epic in its
work-in-progress column. A sprint card that names epics, and dates that drift out of
step with the work, made two sources of truth for what a board is doing; the epic in
progress is the only one left. Sprints, the date fields and the notes built on them go,
which breaks tool arguments, write answers and the `unserved` findings, hence the major
release.

### Removed

- Sprints: `KANEO_SPRINT_PROJECT` is no longer read, and is ignored if still set. No
  tool reads a sprint card or its goal lines any more.
- The goal-model notes after ` · ` on the answers of `start_card`, `move_card`,
  `file_card` and `link`: `an epic is not pulled`, `not linked to an open sprint card`,
  `serves no epic`, `serves none of the sprint's epics (…)` and `epic check failed: …`.
  `unserved` is the one check, and `serves` is still refused when wrong.
- The `start` and `due` arguments of `file_card` and `edit_card`, and the dates in the
  `card_brief` header and the `board_digest` and `list_cards` lines.

### Changed

- `pause_card` sends a card to Backlog, else the board's intake column, else its first
  open column. It never reads the card's links.
- On a board with `Epic label: epic`, `start_card` starts an epic past the cap and
  refuses a second epic in the work-in-progress column, naming the one already there.
  Epics there do not count against the cap, in `start_card` and in `board_digest`.
  Without the line, an epic is a card like any other. A malformed `Epic label:` line
  now refuses `start_card` on that board, as a malformed cap line does, where 1.x only
  noted it.
- `unserved <SLUG>...` keeps its `<ticket>\t<problem>` lines and its exit codes, and
  needs no sprint configuration. It now lists the cards in the work-in-progress column
  that are not under the epic there (`not under <ticket>, the board's goal`), or every
  card there when the board has no epic in progress
  (`no epic in <column>: the board has no goal`), plus one line for a board with two
  epics in progress. A board without the epic line still prints
  `epic checks are off: no "Epic label: epic" line`, and one without a
  work-in-progress column now says so instead of printing nothing.
- A card that still has a start or due date loses both the next time `edit_card` writes
  it. Kaneo clears a start date only through its replacing write, which takes no explicit
  null for a date and stores a date it is not sent as none, so the server sends the card
  back without its dates. That write carries the status and position read a moment
  earlier, so a move landing in between is undone: a narrow race, on dated cards only.
  An edit of a dateless card still uses the single-field routes, which race with
  nothing.

### Added

- `kaneo-workflow-mcp clear-dates <SLUG> [--dry-run]` clears start and due on every card
  of a board, Backlog, planned and archived cards included, once, at the move to 2.0. It
  prints the count and the tickets, writes nothing on a dry run, and a second run finds
  nothing to clear. It reads up to 10,000 cards and refuses a larger board before any
  write. It is a command, not a tool, and is not part of the stable interface.

## [1.3.0] - 2026-11-30

One goal model: a sprint names its epics, planned work sits under one of them, and an
epic is a goal rather than work. Two changes below narrow what 1.2.0 accepted, the epic
label and mid-line rule phrases. They ship as a minor release because 1.2.0 came out the
same day and no board states the epic line yet, so nothing that worked stops working;
it is still declared here.

### Added

- Sprint goals name their epics: lines of the open sprint card that read
  `advances <TICKET>, <TICKET> — …`, in any case, up to the next `—`, `–` or ` - `.
  Planned work that sits under none of them gets
  ` · serves none of the sprint's epics (<tickets>)`. A named card that is not an open
  epic counts for nothing, so a goal that names plain cards puts no false note on the
  sprint's work.
- Planned work with no `related` link to an open sprint card gets
  ` · not linked to an open sprint card`, and pulling an epic, from Sprint or not, gets
  ` · an epic is not pulled`.
- A `related` `link` between a card and an open sprint card checks the card as planned
  work. A link to a closed sprint card records history and checks nothing.
- `kaneo-workflow-mcp unserved <SLUG>...` prints every Sprint and in-progress card of
  those boards that breaks the goal model, one `<ticket>\t<problem>` line each, plus
  sprint cards that name no open epic, a ticket that does not exist, or one that is not
  an open epic. It needs
  `KANEO_SPRINT_PROJECT`, and is meant for a session-start hook.
- A goal-model check that fails on an API error answers ` · epic check failed: <error>`
  instead of staying silent. The write still happens.

### Changed

- The epic label is always `epic`, so the line reads `Epic label: epic` and works as an
  on/off switch. Any other value is an error, read by `project_info` and refused by
  `edit_project_description`.
- `serves` takes an open epic or a card directly under one. A goal deeper down, a closed
  one, or one under no open epic is refused before anything is written.
- A closed epic, one in its project's final column, no longer counts for any check.

### Fixed

- A rule line counts only at the start of a line, after an optional list marker (`- `,
  `* ` or `+ `). A phrase quoted mid-sentence, such as prose that mentions
  `New cards go to:`, no longer states a rule. Every live board read on 2026-11-30 writes
  its rules at a line start, so none changes reading.

## [1.2.0] - 2026-11-30

### Added

- An `Epic label: <label>` line in the project description turns on epic checks. Work
  started from Sprint, or moved into Sprint, that carries no epic label and sits under no
  card that does (through `subtask` links, four levels up) gets ` · serves no epic` on
  the answer of `start_card` or `move_card`, as does a card filed into Sprint without
  `serves`. The write still happens, and a search cut short by its bound stays silent.
- `serves` on `file_card` and `start_card`: names the goal the card serves, checks that it
  reaches an epic and does not sit under the card, and links it as the card's parent in
  the same call.
- `project_info` and `edit_project_description` show the epic label with the other rules,
  and a description edit cannot drop the line.

### Fixed

- rmcp 3.12 and url 2.5.9, for RUSTSEC-2026-0462 and RUSTSEC-2026-0592. The server never
  built rmcp's HTTP client. RUSTSEC-2026-0543 (chrono unmaintained) is waived while rmcp
  still depends on chrono.

## [1.1.0] - 2026-11-04

### Added

- `list_cards`, `board_digest` and `find` print each card's labels on its line
  (` · labels a, b`), so a check by label needs no read per card. `list_cards` and
  `board_digest` take them from Kaneo's task list; `find` reads the workspace's labels
  once per workspace with hits.
- `card_brief` shows the card's start date next to its due date.

## [1.0.0] - 2026-11-04

The first public release.

### Added

- 22 tools for an agent working a Kaneo board: reading cards and boards, the
  `start_card` / `pause_card` / `close_card` lifecycle, decisions of record, comments,
  labels, links, edits and moves.
- Board rules read from the project description (`Work in progress:`, `Column limit:`,
  `New cards go to:`), with fallbacks so that a default Kaneo board works unconfigured.
  A description edit through the server can tighten them but not loosen them.
- Optional sprints through `KANEO_SPRINT_PROJECT`.
- `--version` and `--help`.
- Release archives for `aarch64-apple-darwin`, `x86_64-unknown-linux-musl` and
  `aarch64-unknown-linux-musl`, with `SHA256SUMS` and build provenance attestations.

[3.1.0]: https://github.com/dlepaux/kaneo-workflow-mcp/releases/tag/v3.1.0
[3.0.0]: https://github.com/dlepaux/kaneo-workflow-mcp/releases/tag/v3.0.0
[2.0.0]: https://github.com/dlepaux/kaneo-workflow-mcp/releases/tag/v2.0.0
[1.3.0]: https://github.com/dlepaux/kaneo-workflow-mcp/releases/tag/v1.3.0
[1.2.0]: https://github.com/dlepaux/kaneo-workflow-mcp/releases/tag/v1.2.0
[1.1.0]: https://github.com/dlepaux/kaneo-workflow-mcp/releases/tag/v1.1.0
[1.0.0]: https://github.com/dlepaux/kaneo-workflow-mcp/releases/tag/v1.0.0
