//! The goal model. A board that states `Epic label: epic` holds its goal as
//! the one epic in its work-in-progress column, and the work there should sit
//! under it, through `subtask` links. `start_card` enforces the one epic;
//! `unserved` reports the work that serves no epic in progress, and a walk
//! cut short by its bounds says nothing, since a false report teaches agents
//! to ignore the true ones. `serves` is checked before any write and refused
//! when wrong.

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

/// Reads remembered for one call, since the cards in progress share their
/// parents and `unserved` walks them all.
#[derive(Default)]
pub struct Reads {
    epic: HashMap<String, bool>,
    relations: HashMap<String, Vec<Relation>>,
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

/// Every card of `column` on the board, across pages, with its labels.
pub(crate) async fn column_cards(
    api: &KaneoClient,
    project_id: &str,
    column: &str,
) -> Result<Vec<Task>, ApiError> {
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

/// Whether a card of the task list carries the epic label. The list sends
/// each card's labels with it, so this needs no read.
pub(crate) fn listed_epic(task: &Task) -> bool {
    task.labels
        .iter()
        .any(|l| l.name.eq_ignore_ascii_case(workflow::EPIC_LABEL))
}

/// The cards in progress on `boards` that serve no epic in progress, one
/// `<ticket>\t<problem>` line each, for a session-start hook. A board
/// without the epic line gets one line saying so, and a board with two
/// epics in progress, which only a move made outside this server can cause,
/// gets one line naming them.
pub async fn unserved(api: &KaneoClient, boards: &[String]) -> Result<String, OpError> {
    let mut reads = Reads::default();
    let mut lines = Vec::new();
    for slug in boards {
        let (_, project) = ops::project_by_slug(api, slug).await?;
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
        let columns = api.columns(&project.id).await?;
        let Some(active) = workflow::active_column(&columns, description)? else {
            // Silence would read as "all is well".
            lines.push(format!("{}\t{}", project.slug, RuleError::NoActiveColumn));
            continue;
        };
        let cards = column_cards(api, &project.id, &active.slug).await?;
        let ticket = |t: &Task| format!("{}-{}", project.slug, t.number);
        let (epics, work): (Vec<&Task>, Vec<&Task>) = cards.iter().partition(|t| listed_epic(t));
        let goals: Vec<String> = epics.iter().map(|t| ticket(t)).collect();
        if goals.len() > 1 {
            lines.push(format!(
                "{}\t{} epics in {} ({}): one goal at a time",
                project.slug,
                goals.len(),
                active.name,
                goals.join(", ")
            ));
        }
        for card in work {
            let problem = if epics.is_empty() {
                format!("no epic in {}: the board has no goal", active.name)
            } else {
                let above = ancestry(api, &mut reads, &card.id, None).await?;
                // A cut walk may have stopped below the goal.
                if above.cut || epics.iter().any(|e| above.epics.contains(&e.id)) {
                    continue;
                }
                format!("not under {}, the board's goal", goals.join(" or "))
            };
            lines.push(format!("{}\t{problem}", ticket(card)));
        }
    }
    Ok(lines.join("\n"))
}
