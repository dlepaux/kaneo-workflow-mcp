# kaneo-workflow-mcp

An opinionated [MCP](https://modelcontextprotocol.io) server for [Kaneo](https://kaneo.app)
boards. It is built for AI agents that work cards on a board, and it enforces a card
workflow in code rather than leaving it to the prompt:

- a card enters and leaves the work-in-progress column only through `start_card`,
  `pause_card` and `close_card`, and `start_card` refuses a card when the column is at
  its cap;
- every lifecycle step leaves a record comment (`START`, `PAUSE`, `DONE`) on the card;
- closing a card requires evidence;
- a decision is a `DECISION` comment that has to say who decided, since Kaneo credits
  every write to the API key's owner;
- the record comments cannot be faked through the plain `comment` tool, and they cannot
  be deleted;
- an agent can tighten the board's rules through the server but cannot loosen them.

If you want a general-purpose client for the Kaneo API, use Kaneo's own server,
[`@kaneo/mcp`](https://www.npmjs.com/package/@kaneo/mcp). This one gives you fewer
tools with stricter rules.

## How it differs from `@kaneo/mcp`

| | `@kaneo/mcp` | kaneo-workflow-mcp |
| --- | --- | --- |
| Scope | The Kaneo API, about one tool per endpoint (38 tools) | 22 tools, one per workflow step |
| Board rules | None: any status change is allowed | Work-in-progress cap, lifecycle comments, evidence to close, decisions with provenance |
| Addressing | Internal ids | Tickets (`ABC-12`) and project slugs (`ABC`); the server resolves ids |
| Results | API objects as JSON | Short plain text, sized for an agent's context |
| Runtime | Node.js | One static binary |

## Install

Each release ships archives for `aarch64-apple-darwin`, `x86_64-unknown-linux-musl` and
`aarch64-unknown-linux-musl`, a `SHA256SUMS` file, and a
[build provenance attestation](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations)
for every file. Check the attestation before you run the binary:

```sh
tag=v1.0.0
target=aarch64-apple-darwin
gh release download "$tag" --repo dlepaux/kaneo-workflow-mcp \
  --pattern "kaneo-workflow-mcp-$tag-$target.tar.gz"
gh attestation verify "kaneo-workflow-mcp-$tag-$target.tar.gz" \
  --repo dlepaux/kaneo-workflow-mcp \
  --signer-workflow dlepaux/kaneo-workflow-mcp/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag" \
  --deny-self-hosted-runners
tar -xzf "kaneo-workflow-mcp-$tag-$target.tar.gz" kaneo-workflow-mcp
./kaneo-workflow-mcp --version
```

To build from source instead, you need Rust 1.89 or later:
`cargo install --locked --git https://github.com/dlepaux/kaneo-workflow-mcp --tag v1.0.0`.

## Configuration

The server speaks MCP over stdio, and your MCP client starts it. All configuration comes
from the environment:

| Variable | |
| --- | --- |
| `KANEO_API_URL` | The instance origin, with or without `/api`. Required. Plain `http` is refused except for loopback hosts. |
| `KANEO_API_KEY` | A Kaneo API key, sent as a Bearer token. Required. |
| `KANEO_AGENT`, `KANEO_SESSION`, `KANEO_CARD` | Who is writing: the agent, its session and the card it works. Each goes into the [stamp](#who-wrote-it) on the comments the server writes. Optional. |
| `KANEO_PRESENCE_DIR` | A directory of presence state to read the agent, session and card from at each write, in the order [Who wrote it](#who-wrote-it) gives. Optional. |
| `KANEO_OPERATOR_USER` | The Kaneo user id of the operator, the person whose go a READY is. `kaneo-workflow-mcp whoami`, run with that person's key, prints it. Optional: unset, the server logs a warning at startup and restricts nothing. |
| `KANEO_MAY_PLACE_READY` | `1` or `true` lets this server move or file a card into a Ready column under a key that is not the operator's. Set it only on the server the operator gives their go through; see [The operator's calls](#the-operators-calls). Optional: unset, a move into Ready is the operator's alone. |

A Claude Code entry, for example:

```json
{
  "mcpServers": {
    "kaneo": {
      "command": "/usr/local/bin/kaneo-workflow-mcp",
      "env": { "KANEO_API_URL": "https://kaneo.example.com", "KANEO_API_KEY": "..." }
    }
  }
}
```

One binary can serve several instances. Give each MCP entry its own URL and key.

## Board rules

A new Kaneo project works without any setup. The server reads its rules from the board's
columns and, if they are there, from lines in the project description:

| Description line | Effect | Without the line |
| --- | --- | --- |
| `Work in progress: <column>` | The column `start_card` moves cards into, and that plain moves cannot enter or leave. | The column with slug `doing`, else `in-progress` (Kaneo's default *In Progress*). If there is neither, `start_card` refuses. |
| `Column limit: <column> holds at most <n> cards` | The work-in-progress cap. The column must be the work-in-progress column, and `1 card` reads too. A line that does not parse, or that caps another column, is an error, never a silent "no cap". | No cap. |
| `New cards go to: <column>` | Where `file_card` puts a card when no column is given. | The first column that is neither the work-in-progress column nor the final one. |
| `Epic label: epic` | Turns the goal rules on. Kaneo has no epics, so the workspace label `epic` marks them; the label name is fixed, and any other value is an error. See [The board's goal](#the-boards-goal). | An epic is a card like any other and counts against the cap. `serves` is refused. |

A rule line counts only at the start of a line, after an optional list marker (`- `, `* `
or `+ `), so prose that mentions a phrase mid-sentence states no rule.

Columns are matched by slug or by name, ignoring case and punctuation: `To Do`, `to-do`
and `todo` all match. The final column is the one Kaneo marks final, and only
`close_card` moves a card into it. Moving a card out of it with `move_card` reopens it,
and that is allowed.

`edit_project_description` refuses an edit that drops one of these lines, states one
that does not resolve on the board, moves the work-in-progress column or raises its
cap. Lowering the cap or adding a line is fine. The agents that call the server work
under these rules, so loosening them is done in Kaneo itself.

### The board's goal

With `Epic label: epic` stated, a board works toward one goal at a time: the epic in its
work-in-progress column. A suggested wording for what the label means, to put where the
board's people and agents read it:

> A goal: started when the board takes it on, never worked directly; the work is in its
> subtasks.

- **One epic in progress.** `start_card` starts an epic like any card, but refuses a
  second one while another epic is in the work-in-progress column, and names the one
  already there. Taking over the epic already in progress is allowed.
- **The goal is not work.** An epic is exempt from the cap and does not count against
  it: the cap counts the work. `board_digest` counts the same way.
- **The work sits under the goal.** A card in progress should sit under the epic in
  progress through `subtask` links, within four levels and seven parents read.
- **`serves` names the goal.** On `start_card` and `file_card` it takes an open epic, or
  a card directly under one, and links it as the card's parent. A deeper card, a closed
  one (in its project's final column), a card under no open epic, or one sitting under
  the card itself is refused before anything is written. The search for that last case
  is bounded too, so a loop more than four levels up, or past seven parents, goes
  unseen.

To list the work in progress that is not under the goal, run the binary with the
`unserved` command and the board slugs, under the same environment as the server:

```sh
kaneo-workflow-mcp unserved ABC OPS
```

It prints one `<ticket>\t<problem>` line per card in progress that is not under the epic
in progress, or every such card when there is no epic in progress, and nothing when all
is well. A board with two epics in progress, which only a move made outside the server
can cause, gets one line naming them. A walk cut short by its bounds says nothing, since
a false report teaches agents to ignore the true ones. A board without the line prints
`<slug>\tepic checks are off: no "Epic label: epic" line`. It exits 0 with or without
findings, and 1, with the reason on stderr, when it cannot read the boards.

### Pausing

`pause_card` takes a card out of the work-in-progress column, and refuses a card that is
not in it. The card goes to `backlog`. If the board has no such column, the card goes to
the intake column, and then to the first open column. A pause never lands in
the work-in-progress or the final column.

Kaneo has no compare-and-set, so the cap is checked, not locked: two agents that start a
card in the same instant can both pass a cap with one place left.

Record comments are stamped in UTC:

```text
START 2026-10-27 10:05Z — agent-1 — plan
PAUSE 2026-10-27 10:05Z — agent-1 — state Next: next step
DONE 2026-10-27 10:05Z — agent-1 — evidence
DECISION 2026-10-27 — choice

Why: reasoning
Overruled: concern (optional)
Covers: scope (optional)
Provenance: who decided
```

## Who wrote it

Kaneo credits every write to the owner of the API key, so when several agents share one
key the board cannot tell them apart. The server ends every comment it writes (START,
PAUSE, DONE, DECISION and plain) with a stamp, after a blank line:

```text
Stamp: agent=<agent> session=<session> card=<card>
```

The stamp is always the comment's last line, has exactly these three fields in this
order, and starts with the fixed prefix `Stamp: `, so a parser finds it with one match
and the record line at the top of the comment reads as before. A value is one token:
whitespace becomes `_`, control characters are dropped, and it stops at 80 characters.
A value the server cannot find is written `unknown`, never guessed, and the write goes
through. `card_brief` shows a stamped comment as
`[<time> <agent> (card <card>, session <session>) via <account>] <text>`. `edit_comment`
replaces the comment's stamp with the editor's.

Each field is resolved at each write, from the first source that has it:

| Field | Order |
| --- | --- |
| `agent` | `KANEO_AGENT`, then the presence state, then `unknown` |
| `session` | `KANEO_SESSION`, then the presence state, then `unknown` |
| `card` | this process's own start, then the presence state, then `KANEO_CARD`, then `unknown` |

The environment names who the process is, so it comes first for the agent and the
session. The card is what moves during a session, so the newest word on it wins, and
`KANEO_CARD`, set when the session began, comes last. The presence state is read when
`KANEO_PRESENCE_DIR` is set and has an entry for this server's parent process (the MCP
client).

This process's own start is the card of its latest `start_card` whose `session` argument
is the resolved agent (ignoring case), until this process pauses or closes that card. It
counts only while the agent and session writing are the ones that started it, and never
when the agent is unknown. A start written for another session, such as a coordinator
starting a card for a worker, does not count. It is kept in memory only, and the START
itself is stamped with the card it starts.

An empty `KANEO_AGENT`, `KANEO_SESSION` or `KANEO_CARD`, or one set to `unknown`, counts
as unset. In a pooled MCP host such as omp, where one server process serves several
sessions, clear these variables, and the stamp writes `unknown` where presence has no
answer.

The presence directory holds `pid/<pid>`, a file whose content is a session id, and
`<session>.json`, an object with the string fields `session` (equal to the file's name),
`agent`, `card` and `state`. A `state` of `left` names no card. The server reads only
inside the directory, takes the session id only when it is 1 to 64 letters, digits, `_` or
`-`, caps each file's size, and drops a field that does not look
like an agent name or a ticket. Any failure falls through to the next source and never
blocks a write; each one is counted and logged to stderr.

Card edits (`edit_card`, `move_card`, labels and links) carry no stamp: Kaneo has nowhere
to put one, so their author is still the key's owner.

### The operator's calls

Some calls are the operator's alone. When `KANEO_OPERATOR_USER` is set, the server reads
the key's user once (`GET /api/user/me`) at the first write that needs it, and under a key
that is not the operator's it refuses, before writing anything:

- a READY in any of its forms: a comment whose first word is `READY` (after any Markdown
  emphasis or list marker), an edit that makes one, the label `ready`, and `move_card` or
  `file_card` into a column named Ready;
- a DECISION whose provenance names the operator (any part of their workspace member
  name, as a whole word) without quoting them, as `"…"` (or `“…”`, `«…»`, `„…“`) or as a
  line starting `>`. A call the session made alone, with its evidence, is fine.

The refusal says why. The operator's go is the card moved into the board's Ready column,
on their word, by the one server that may place it (below): a READY comment is no go, and
nothing reads one. Asking for a READY
in prose, and setting or removing `operator-decision`, stay open to every key. When the
key's user cannot be read, the guarded write fails and the next one reads it again.

When the operator gives their go through one session that writes with the shared key,
set `KANEO_MAY_PLACE_READY=1` (or `true`) on that session's server alone. There,
`move_card` and `file_card` into a Ready column are allowed under any key, and the
startup line says so. Everything else above stays refused: a READY comment, an edit that
makes one, the `ready` label and an unquoted DECISION. Every other server keeps the
refusal, so set it on no server an agent works through. Unset, blank or any other value
refuses, and a value the server does not know gets a startup warning.

This guards against an agent's mistake, not an attack: anyone holding the key can call
Kaneo directly. Whatever acts on a READY must check the Kaneo actor of the write itself.

## Tools

| Tool | What it does |
| --- | --- |
| `card_brief` | Header, labels, relations, every DECISION comment, the newest comments and the description, in one call. |
| `start_card` | Refuses at the cap, otherwise posts START and moves the card to the work-in-progress column. A card already there is being taken over, so the cap does not apply. With the epic line, an epic ignores the cap and is refused while another epic is in progress. `serves` names the goal (an open epic, or a card directly under one) and links it as the card's parent first. |
| `pause_card` | Posts PAUSE and moves a card in progress out, as described above. `needs_decision` also adds the workspace label `operator-decision`. |
| `close_card` | Requires evidence, posts DONE and moves the card to the final column. |
| `decide` | Posts a DECISION comment. Provenance is required, and must quote the operator when it credits them under another key. |
| `board_digest` | Open columns with their cards and each card's labels, counts for Backlog and the final column, and the work-in-progress column against its cap. |
| `comment` | Posts a plain comment. Text starting with START, PAUSE, DONE or DECISION is refused, and so is a READY under a key that is not the operator's. |
| `find` | Searches cards, one line per card with its labels. A full ticket ranks first. |
| `label`, `unlabel` | Attaches a workspace label by name, or removes a card's copy of it. |
| `file_card` | Files a card in the intake column unless given another column. Never into the work-in-progress or the final column. Answers the new ticket. `serves` is checked before the card is filed and linked as its parent after. |
| `link`, `unlink` | `blocks`, `subtask` (the ticket is the parent) or `related`, between two cards anywhere in the workspace. Linking twice is a no-op. |
| `edit_card` | Any subset of title, description, priority and assignee. The assignee takes `none` to clear. |
| `move_card` | Moves a card to any other column of its project, or to a column of another project, and answers the card's new ticket. |
| `edit_comment`, `delete_comment` | Takes a comment id, checked to belong to the card. An edit keeps the comment's kind. Only plain comments can be deleted. |
| `list_cards` | A project's cards by creation date with their labels, paged, optionally one column. |
| `card_activity` | When the card was created and each status change. |
| `project_info` | Columns, the rules the server reads, and the whole description. |
| `edit_project_description` | Replaces the description, refusing an edit that loosens the rules, and answers the rules it now states. |
| `projects` | Every project the key can see, by workspace, with the workspace's label names. |

Writes to a card answer `ok <ticket>`, plus `→ <column>` when the card moved, and
`· unassigned` when a move to another project dropped the assignee. Writes to a comment
answer `ok <comment id>`. `link` and `unlink` answer `ok <ticket> <kind> <ticket>`, and
`edit_project_description` answers `ok <project id> · <rules>`. Errors come back as tool
errors that the agent can read.

### Cards keep no dates

Cards carry no start or due date: no tool sets or shows one. A card that still has one
from before 2.0 loses both the next time `edit_card` writes it, since only Kaneo's
replacing write can clear a start date, and that write sends the card back without
them. That write also sends back the status and position it read a moment earlier, so a
move that lands in between is undone: a narrow race on those cards only, until they are
cleared. To clear a whole board at once, Backlog and archived cards included:

```sh
kaneo-workflow-mcp clear-dates ABC --dry-run
kaneo-workflow-mcp clear-dates ABC
```

It prints the count and the tickets, and a second run finds nothing to clear. It reads up
to 10,000 cards, and refuses a larger board before writing anything. It exists for the
move to 2.0 and may go in a minor release.

## Versioning

This project follows [Semantic Versioning](https://semver.org). The public interface,
which a minor or patch release will not break, is:

- the tool names, their argument names and types, and what each tool enforces;
- the description lines above and how they are read;
- the record comment formats (`START`, `PAUSE`, `DONE`, `DECISION`) and the stamp line
  that ends every comment the server writes, which other tools may parse;
- the write answers listed under Tools, up to the `<rules>` text after `ok <project id> ·`;
- the environment variables, the command-line flags and commands (`unserved` and its
  `<ticket>\t<problem>` lines, `whoami` and its `<id>\t<name>` line), the exit codes (0, 1 when the server or a command stops
  on an error, 2 for an unknown or malformed argument), and the release asset names.

The server follows the Kaneo API of its release date, and the contract tests check it
against a real instance. Keeping up with a Kaneo API change behind the same interface
is a minor or patch release. A Kaneo change that forces the interface above to change
is a major one.

The layout of read results (`card_brief`, `board_digest` and the like) and the wording of
error messages are for agents to read. They may change in any release. The Rust library
inside the crate is internal and not covered.

## Development

```sh
cargo test                                  # unit, mock-Kaneo and stdio tests; no real instance
cargo clippy --all-targets -- -D warnings
cargo deny check
KANEO_API_URL=... KANEO_API_KEY=... KANEO_CONTRACT_TICKET=ABC-12 \
  cargo test --test contract -- --ignored   # read-only checks against a real Kaneo
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).

## Licence

MIT, see [LICENSE](LICENSE).
