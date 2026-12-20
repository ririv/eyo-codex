use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::Turn;

pub(crate) const THREAD_TURNS_DEFAULT_LIMIT: usize = 50;
pub(crate) const THREAD_TURNS_MAX_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThreadTurnsPage {
    pub(crate) turns: Vec<Turn>,
    pub(crate) next_cursor: Option<String>,
    pub(crate) backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ThreadTurnsPaginationError {
    InvalidCursor,
    MissingAnchor,
    SerializeCursor(String),
}

impl std::fmt::Display for ThreadTurnsPaginationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCursor => write!(f, "invalid cursor"),
            Self::MissingAnchor => write!(f, "invalid cursor: anchor turn is no longer present"),
            Self::SerializeCursor(err) => write!(f, "failed to serialize cursor: {err}"),
        }
    }
}

impl std::error::Error for ThreadTurnsPaginationError {}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadTurnsCursor {
    turn_id: String,
    include_anchor: bool,
}

pub(crate) fn paginate_thread_turns(
    turns: &[Turn],
    cursor: Option<&str>,
    limit: Option<u32>,
    sort_direction: SortDirection,
) -> Result<ThreadTurnsPage, ThreadTurnsPaginationError> {
    if turns.is_empty() {
        return Ok(ThreadTurnsPage {
            turns: Vec::new(),
            next_cursor: None,
            backwards_cursor: None,
        });
    }

    let anchor = cursor.map(parse_thread_turns_cursor).transpose()?;
    let page_size = limit
        .map(|value| value as usize)
        .unwrap_or(THREAD_TURNS_DEFAULT_LIMIT)
        .clamp(1, THREAD_TURNS_MAX_LIMIT);

    let anchor_index = anchor
        .as_ref()
        .and_then(|anchor| turns.iter().position(|turn| turn.id == anchor.turn_id));
    if anchor.is_some() && anchor_index.is_none() {
        return Err(ThreadTurnsPaginationError::MissingAnchor);
    }

    let mut keyed_turns = turns.iter().enumerate().collect::<Vec<_>>();
    match sort_direction {
        SortDirection::Asc => {
            if let (Some(anchor), Some(anchor_index)) = (anchor.as_ref(), anchor_index) {
                keyed_turns.retain(|(index, _)| {
                    if anchor.include_anchor {
                        *index >= anchor_index
                    } else {
                        *index > anchor_index
                    }
                });
            }
        }
        SortDirection::Desc => {
            keyed_turns.reverse();
            if let (Some(anchor), Some(anchor_index)) = (anchor.as_ref(), anchor_index) {
                keyed_turns.retain(|(index, _)| {
                    if anchor.include_anchor {
                        *index <= anchor_index
                    } else {
                        *index < anchor_index
                    }
                });
            }
        }
    }

    let more_turns_available = keyed_turns.len() > page_size;
    keyed_turns.truncate(page_size);
    let backwards_cursor = keyed_turns
        .first()
        .map(|(_, turn)| serialize_thread_turns_cursor(&turn.id, /*include_anchor*/ true))
        .transpose()?;
    let next_cursor = if more_turns_available {
        keyed_turns
            .last()
            .map(|(_, turn)| serialize_thread_turns_cursor(&turn.id, /*include_anchor*/ false))
            .transpose()?
    } else {
        None
    };
    let turns = keyed_turns
        .into_iter()
        .map(|(_, turn)| turn.clone())
        .collect();

    Ok(ThreadTurnsPage {
        turns,
        next_cursor,
        backwards_cursor,
    })
}

fn serialize_thread_turns_cursor(
    turn_id: &str,
    include_anchor: bool,
) -> Result<String, ThreadTurnsPaginationError> {
    serde_json::to_string(&ThreadTurnsCursor {
        turn_id: turn_id.to_string(),
        include_anchor,
    })
    .map_err(|err| ThreadTurnsPaginationError::SerializeCursor(err.to_string()))
}

fn parse_thread_turns_cursor(
    cursor: &str,
) -> Result<ThreadTurnsCursor, ThreadTurnsPaginationError> {
    serde_json::from_str(cursor).map_err(|_| ThreadTurnsPaginationError::InvalidCursor)
}

#[cfg(test)]
mod tests {
    use super::ThreadTurnsPaginationError;
    use super::paginate_thread_turns;
    use codex_app_server_protocol::SortDirection;
    use codex_app_server_protocol::Turn;
    use codex_app_server_protocol::TurnItemsView;
    use codex_app_server_protocol::TurnStatus;
    use pretty_assertions::assert_eq;

    fn turn(id: &str) -> Turn {
        Turn {
            id: id.to_string(),
            items: Vec::new(),
            root_turn_id: None,
            items_view: TurnItemsView::Full,
            status: TurnStatus::Completed,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
        }
    }

    #[test]
    fn desc_pages_from_newest_to_oldest() {
        let turns = vec![turn("one"), turn("two"), turn("three")];
        let first_page = paginate_thread_turns(&turns, None, Some(2), SortDirection::Desc).unwrap();
        assert_eq!(first_page.turns, vec![turn("three"), turn("two")]);

        let second_page = paginate_thread_turns(
            &turns,
            first_page.next_cursor.as_deref(),
            Some(2),
            SortDirection::Desc,
        )
        .unwrap();
        assert_eq!(second_page.turns, vec![turn("one")]);
        assert_eq!(second_page.next_cursor, None);
    }

    #[test]
    fn backwards_cursor_includes_anchor_for_reverse_sync() {
        let turns = vec![turn("one"), turn("two"), turn("three")];
        let first_page = paginate_thread_turns(&turns, None, Some(2), SortDirection::Desc).unwrap();
        let backwards_cursor = first_page.backwards_cursor.as_deref();
        let reverse_page =
            paginate_thread_turns(&turns, backwards_cursor, Some(10), SortDirection::Asc).unwrap();

        assert_eq!(reverse_page.turns, vec![turn("three")]);
    }

    #[test]
    fn missing_anchor_is_rejected() {
        let turns = vec![turn("one"), turn("two")];
        let first_page = paginate_thread_turns(&turns, None, Some(1), SortDirection::Desc).unwrap();
        let changed_turns = vec![turn("one")];
        let err = paginate_thread_turns(
            &changed_turns,
            first_page.backwards_cursor.as_deref(),
            Some(10),
            SortDirection::Asc,
        )
        .unwrap_err();

        assert_eq!(err, ThreadTurnsPaginationError::MissingAnchor);
    }
}
