//! The goal model. A card is in the sprint when a `related` link ties it to
//! an open card on the sprints project. That card's goals name the epics they
//! advance, and the work in the sprint should sit under one of them, through
//! `subtask` links. These checks only warn: they answer notes, never
//! refusals, and a check that cannot finish says so and lets the write stand.
//! `serves` is the exception, as an argument the caller chose: it is checked
//! before any write and refused when wrong.

use std::collections::{HashMap, HashSet};

use crate::api::{ApiError, KaneoClient};
use crate::model::{Relation, Task};
use crate::ops::{self, Card, OpError};
use crate::render;
use crate::workflow::{self, RuleError, Ticket};

/// The most parents one walk reads, at two reads each. Past this bound, or
/// past `EPIC_DEPTH` levels, the walk is cut, and a cut walk never warns: a
/// false warning teaches agents to ignore the true ones.
const EPIC_VISITS: usize = 7;

/// The epics an open sprint card's goals name.
pub struct SprintGoals {
    /// The named open epics, by ticket and by id.
    tickets: Vec<String>,
    ids: Vec<String>,
    /// Named tickets Kaneo does not know: a typo matches no card, and
    /// `unserved` says so rather than failing the whole report.
    missing: Vec<String>,
    /// Named cards that are not an open epic. No walk could meet them, so
    /// counting them would put a false note on every card of the sprint.
    not_epics: Vec<String>,
}

/// Reads remembered for one call, since the cards of a sprint share their
/// epics and `unserved` walks them all.
#[derive(Default)]
pub struct Reads {
    epic: HashMap<String, bool>,
    relations: HashMap<String, Vec<Relation>>,
    goals: HashMap<String, SprintGoals>,
}

impl Reads {
    async fn is_epic(&mut self, api: &KaneoClient, id: &str) -> Result<bool, ApiError> {
        if let Some(&known) = self.epic.get(id) {
            return Ok(known);
        }
        let epic = workflow::has_label(&api.task_labels(id).await?, workflow::EPIC_LABEL);
        self.epic.insert(id.to_owned(), epic);
        Ok(epic)
    }

    async fn relations(&mut self, api: &KaneoClient, id: &str) -> Result<&[Relation], ApiError> {
        if !self.relations.contains_key(id) {
            let read = api.relations(id).await?;
            self.relations.insert(id.to_owned(), read);
        }
        Ok(&self.relations[id])
    }

    /// The epics the sprint card `ticket` names, each resolved to its id so
    /// a walk can meet it.
    async fn goals(&mut self, api: &KaneoClient, ticket: &str) -> Result<&SprintGoals, ApiError> {
        if !self.goals.contains_key(ticket) {
            let card = api.task_by_ticket(ticket).await?;
            let named = workflow::goal_epics(card.description.as_deref().unwrap_or(""));
            let mut goals = SprintGoals {
                tickets: Vec::new(),
                ids: Vec::new(),
                missing: Vec::new(),
                not_epics: Vec::new(),
            };
            for epic in named.iter().map(Ticket::to_string) {
                let task = match api.task_by_ticket(&epic).await {
                    Ok(task) => task,
                    Err(ApiError::Http { status: 404, .. }) => {
                        goals.missing.push(epic);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                if self.is_epic(api, &task.id).await? && !closed(api, &task).await? {
                    goals.ids.push(task.id);
                    goals.tickets.push(epic);
                } else {
                    goals.not_epics.push(epic);
                }
            }
            self.goals.insert(ticket.to_owned(), goals);
        }
        Ok(&self.goals[ticket])
    }
}

/// Whether `task` sits in a final column of its project.
pub(crate) async fn closed(api: &KaneoClient, task: &Task) -> Result<bool, ApiError> {
    Ok(api
        .columns(&task.project_id)
        .await?
        .iter()
        .any(|c| c.is_final && c.slug == task.status))
}

/// What a walk up a card's `subtask` parents found.
#[derive(Debug, Default)]
pub(crate) struct Ancestry {
    /// The open epics above the card, nearest first.
    pub epics: Vec<String>,
    /// The walk met the card `child` above it.
    pub below: bool,
    /// The bounds cut the walk short, so what it did not find may be there.
    pub cut: bool,
}

/// Parents of `id` not met yet, marked as met, with whether each is closed.
fn parents(relations: &[Relation], id: &str, seen: &mut HashSet<String>) -> Vec<(String, bool)> {
    workflow::subtask_parents(relations, id)
        .into_iter()
        .filter(|p| seen.insert(p.id.clone()))
        .map(|p| (p.id.clone(), p.is_completed))
        .collect()
}

/// Every open epic above `id`, level by level, within the bounds. A closed
/// epic does not count, but the walk goes on above it. With a `child`, the
/// walk stops where it meets it: linking `id` under `child` would close a
/// loop.
pub(crate) async fn ancestry(
    api: &KaneoClient,
    reads: &mut Reads,
    id: &str,
    child: Option<&str>,
) -> Result<Ancestry, ApiError> {
    let mut seen = HashSet::from([id.to_owned()]);
    let mut out = Ancestry::default();
    let mut level = parents(reads.relations(api, id).await?, id, &mut seen);
    let mut visits = 0;
    for _ in 0..workflow::EPIC_DEPTH {
        let mut above = Vec::new();
        for (parent, closed) in level {
            if Some(parent.as_str()) == child {
                out.below = true;
                return Ok(out);
            }
            if visits == EPIC_VISITS {
                out.cut = true;
                return Ok(out);
            }
            visits += 1;
            if !closed && reads.is_epic(api, &parent).await? {
                out.epics.push(parent.clone());
            }
            above.extend(parents(
                reads.relations(api, &parent).await?,
                &parent,
                &mut seen,
            ));
        }
        if above.is_empty() {
            return Ok(out);
        }
        level = above;
    }
    out.cut = true;
    Ok(out)
}

/// The card a `serves` argument names, checked before any write. The board
/// must turn the epic checks on, and the goal must be an open epic or sit
/// directly under one, in the same workspace: a card linked under it then
/// lands at most two levels below the epic, which is all the Goals page
/// shows. `child`, the card that will go under it, must not be above it.
pub(crate) async fn served(
    api: &KaneoClient,
    reads: &mut Reads,
    raw: &str,
    workspace: &str,
    board: &str,
    description: &str,
    child: Option<(&Ticket, &str)>,
) -> Result<Card, OpError> {
    if !workflow::epics_checked(description)? {
        return Err(RuleError::NoEpicLabel(board.to_owned()).into());
    }
    let goal = ops::card(api, raw).await?;
    if ops::workspace_of(&goal.task)? != workspace {
        return Err(RuleError::CrossWorkspace(board.to_owned(), goal.ticket.to_string()).into());
    }
    let id = goal.task.id.as_str();
    if closed(api, &goal.task).await?
        || !(reads.is_epic(api, id).await? || under_an_epic(api, reads, &goal).await?)
    {
        return Err(RuleError::ServesNoEpic(goal.ticket.to_string()).into());
    }
    if let Some((ticket, child_id)) = child
        && ancestry(api, reads, id, Some(child_id)).await?.below
    {
        return Err(RuleError::GoalUnderCard {
            goal: goal.ticket.to_string(),
            ticket: ticket.to_string(),
        }
        .into());
    }
    Ok(goal)
}

/// Whether one of the goal's open parents is an epic.
async fn under_an_epic(api: &KaneoClient, reads: &mut Reads, goal: &Card) -> Result<bool, OpError> {
    let id = goal.task.id.as_str();
    let open: Vec<String> = workflow::subtask_parents(reads.relations(api, id).await?, id)
        .into_iter()
        .filter(|p| !p.is_completed)
        .map(|p| p.id.clone())
        .collect();
    if open.len() > EPIC_VISITS {
        return Err(RuleError::EpicSearchCut(goal.ticket.to_string()).into());
    }
    for parent in &open {
        if reads.is_epic(api, parent).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What is wrong with a card in the sprint.
#[derive(Debug, PartialEq, Eq)]
pub enum Finding {
    /// An epic is a container: its subtasks are pulled, never the epic.
    IsEpic,
    /// In the Sprint column, but linked to no open sprint card.
    NotLinked,
    /// Under no open epic.
    NoEpic,
    /// Under epics, but none that its sprint's goals name, which are these.
    OffGoal(Vec<String>),
}

/// The sprints project, as the server's configuration names it.
pub struct SprintBoard {
    pub id: String,
    pub slug: String,
}

/// The sprints project in `workspace`, if the boards there run sprints.
pub async fn sprint_board(
    api: &KaneoClient,
    workspace: &str,
    slug: Option<&str>,
) -> Result<Option<SprintBoard>, ApiError> {
    let Some(slug) = slug else {
        return Ok(None);
    };
    Ok(api
        .projects(workspace)
        .await?
        .into_iter()
        .find(|p| p.slug.eq_ignore_ascii_case(slug))
        .map(|p| SprintBoard {
            id: p.id,
            slug: p.slug,
        }))
}

/// The tickets of the open sprint cards `id` is linked to.
async fn sprint_cards(
    api: &KaneoClient,
    reads: &mut Reads,
    id: &str,
    sprint: &SprintBoard,
) -> Result<Vec<String>, ApiError> {
    let relations = reads.relations(api, id).await?;
    Ok(workflow::open_sprint_links(relations, id, &sprint.id)
        .into_iter()
        .map(|card| format!("{}-{}", sprint.slug, card.number))
        .collect())
}

/// What is wrong with the card `id` as planned work. With a `goal`, the card
/// is about to go under it, so the epics are the goal's. Without a sprints
/// project, only the epic checks run.
pub async fn findings(
    api: &KaneoClient,
    reads: &mut Reads,
    id: &str,
    goal: Option<&str>,
    sprint: Option<&SprintBoard>,
) -> Result<Vec<Finding>, ApiError> {
    if reads.is_epic(api, id).await? {
        return Ok(vec![Finding::IsEpic]);
    }
    let mut found = Vec::new();
    let linked = match sprint {
        Some(sprint) => sprint_cards(api, reads, id, sprint).await?,
        None => Vec::new(),
    };
    if sprint.is_some() && linked.is_empty() {
        found.push(Finding::NotLinked);
    }
    let reached = match goal {
        Some(goal) => {
            let mut above = ancestry(api, reads, goal, None).await?;
            if reads.is_epic(api, goal).await? {
                above.epics.insert(0, goal.to_owned());
            }
            above
        }
        None => ancestry(api, reads, id, None).await?,
    };
    if reached.epics.is_empty() {
        if !reached.cut {
            found.push(Finding::NoEpic);
        }
        return Ok(found);
    }
    // A cut walk may have stopped below the named epic.
    if reached.cut {
        return Ok(found);
    }
    let (mut named, mut ids) = (Vec::new(), HashSet::new());
    for card in &linked {
        let goals = reads.goals(api, card).await?;
        // Two open sprint cards can name the same epic: list it once.
        for ticket in &goals.tickets {
            if !named.contains(ticket) {
                named.push(ticket.clone());
            }
        }
        ids.extend(goals.ids.iter().cloned());
    }
    // A sprint whose goals name no epic cannot be checked against: unserved
    // reports the sprint card instead of every card in it.
    if !ids.is_empty() && !reached.epics.iter().any(|e| ids.contains(e)) {
        found.push(Finding::OffGoal(named));
    }
    Ok(found)
}

/// The notes a write into the sprint answers with. The write stands either
/// way, so a check that cannot finish says so instead of failing it.
pub async fn sprint_notes(
    api: &KaneoClient,
    reads: &mut Reads,
    id: &str,
    goal: Option<&str>,
    workspace: &str,
    sprint_slug: Option<&str>,
) -> String {
    let found = async {
        let sprint = sprint_board(api, workspace, sprint_slug).await?;
        findings(api, reads, id, goal, sprint.as_ref()).await
    };
    match found.await {
        Ok(found) => render::notes(&found),
        Err(e) => render::check_failed(e),
    }
}

/// The note for pulling `id` when it is an epic, as work started from
/// outside the sprint is checked for nothing else.
pub async fn epic_note(api: &KaneoClient, reads: &mut Reads, id: &str) -> String {
    match reads.is_epic(api, id).await {
        Ok(true) => render::notes(&[Finding::IsEpic]),
        Ok(false) => String::new(),
        Err(e) => render::check_failed(e),
    }
}

/// Every card of `column` on the board, across pages.
async fn column_cards(
    api: &KaneoClient,
    project_id: &str,
    column: &str,
) -> Result<Vec<crate::model::Task>, ApiError> {
    let mut cards = Vec::new();
    for page in 1..=ops::MAX_PAGES {
        let read = api.tasks(project_id, Some(column), page).await?;
        cards.extend(
            read.data
                .columns
                .into_iter()
                .filter(|c| c.slug == column)
                .flat_map(|c| c.tasks),
        );
        if page >= read.pagination.total_pages {
            break;
        }
    }
    Ok(cards)
}

/// The open cards of the sprints project: the sprints running now.
async fn open_sprints(api: &KaneoClient, sprint: &SprintBoard) -> Result<Vec<String>, ApiError> {
    let mut open = Vec::new();
    for page in 1..=ops::MAX_PAGES {
        let read = api.tasks(&sprint.id, None, page).await?;
        open.extend(
            read.data
                .columns
                .iter()
                .filter(|c| !c.is_final)
                .flat_map(|c| &c.tasks)
                .map(|t| format!("{}-{}", sprint.slug, t.number)),
        );
        if page >= read.pagination.total_pages {
            break;
        }
    }
    Ok(open)
}

/// The cards of `boards` that break the goal model, one `<ticket>\t<problem>`
/// line each, for the session-start hook: every card in a Sprint column, and
/// every in-progress card linked to an open sprint. In-progress work with no
/// sprint link is unplanned by the board rules and passes. A board without
/// the epic line, and a sprint whose goals name no open epic, get a line too.
pub async fn unserved(
    api: &KaneoClient,
    sprint_slug: &str,
    boards: &[String],
) -> Result<String, OpError> {
    let mut reads = Reads::default();
    let mut lines = Vec::new();
    let mut sprints_seen = HashSet::new();
    for slug in boards {
        let (workspace, project) = ops::project_by_slug(api, slug).await?;
        let description = project.description.as_deref().unwrap_or("");
        match workflow::epics_checked(description) {
            Ok(true) => {}
            Ok(false) => {
                lines.push(format!("{}\t{}", project.slug, render::EPICS_OFF));
                continue;
            }
            Err(e) => {
                lines.push(format!("{}\t{e}", project.slug));
                continue;
            }
        }
        let Some(sprint) = sprint_board(api, &workspace, Some(sprint_slug)).await? else {
            lines.push(format!(
                "{}\tno {sprint_slug} project in its workspace",
                project.slug
            ));
            continue;
        };
        if sprints_seen.insert(sprint.id.clone()) {
            let open = open_sprints(api, &sprint).await?;
            if open.is_empty() {
                lines.push(format!("{}\tno open sprint card", sprint.slug));
            }
            for card in open {
                let goals = reads.goals(api, &card).await?;
                if goals.tickets.is_empty() {
                    lines.push(format!("{card}\tits goals name no open epic"));
                }
                for missing in &goals.missing {
                    lines.push(format!(
                        "{card}\tits goals name {missing}, which does not exist"
                    ));
                }
                for named in &goals.not_epics {
                    lines.push(format!(
                        "{card}\tits goals name {named}, which is not an open epic"
                    ));
                }
            }
        }
        let columns = api.columns(&project.id).await?;
        let active = workflow::active_column(&columns, description)?.map(|c| c.slug.clone());
        let planned = columns
            .iter()
            .any(|c| c.slug == workflow::SPRINT)
            .then(|| workflow::SPRINT.to_owned());
        for column in [planned, active].into_iter().flatten() {
            for card in column_cards(api, &project.id, &column).await? {
                let ticket = format!("{}-{}", project.slug, card.number);
                let id = card.id.as_str();
                if column != workflow::SPRINT
                    && sprint_cards(api, &mut reads, id, &sprint).await?.is_empty()
                {
                    continue;
                }
                for finding in findings(api, &mut reads, id, None, Some(&sprint)).await? {
                    lines.push(format!("{ticket}\t{}", render::finding(&finding)));
                }
            }
        }
    }
    Ok(lines.join("\n"))
}
