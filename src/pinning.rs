//! The current weekly overview pinned in each room it went to, the one before unpinned, through
//! the shared `mxbot_common::pins` (the room's list as the server has it now: pins of others
//! stay). Where the bot may not pin (its power level), nothing happens: logged once per room.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex as StdMutex},
};

use mxbot_common::{
    matrix_sdk::ruma::{OwnedEventId, OwnedRoomId},
    pins::{self, PinOutcome, Pins},
};
use tracing::{debug, info, warn};

use crate::BotState;

/// The overviews a room did not let the bot pin, in this process: not asked again (the next
/// overview, or a restart, tries again); the rooms whose refusal is logged.
#[derive(Clone, Default)]
pub struct Refusals(Arc<StdMutex<Refused>>);

#[derive(Default)]
struct Refused {
    overviews: HashSet<(String, String)>,
    logged: HashSet<String>,
}

impl Refusals {
    fn has(&self, room: &str, event: &str) -> bool {
        let refused = self.0.lock().expect("pin refusals");
        refused
            .overviews
            .contains(&(room.to_owned(), event.to_owned()))
    }

    /// Note the refusal; whether it is the room's first (to be logged).
    fn note(&self, room: &str, event: &str) -> bool {
        let mut refused = self.0.lock().expect("pin refusals");
        refused
            .overviews
            .insert((room.to_owned(), event.to_owned()));
        refused.logged.insert(room.to_owned())
    }
}

/// Pin the overview in each room where it is not pinned yet (switched on): after an overview is
/// posted, and at each look at the week (a pin that failed is tried again then). An overview the
/// bot pinned once is not pinned again (someone may have unpinned it on purpose).
pub async fn keep_pinned(state: &BotState) {
    if !state.schedule.get().weekly_pin {
        return;
    }
    let Some(week) = state.week.get() else {
        return;
    };
    for (room_id, event) in &week.messages {
        let before = week.pinned.get(room_id);
        if before == Some(event) || state.pin_refusals.has(room_id, event) {
            continue;
        }
        let (Ok(room_id_parsed), Ok(event_id)) = (
            OwnedRoomId::try_from(room_id.as_str()),
            OwnedEventId::try_from(event.as_str()),
        ) else {
            continue;
        };
        let Some(room) = state.bot.client.get_room(&room_id_parsed) else {
            continue;
        };
        let before: Option<OwnedEventId> =
            before.and_then(|e| OwnedEventId::try_from(e.as_str()).ok());
        let change = Pins::new().unpin(before.as_deref()).pin(&event_id);
        match pins::apply(&room, &change).await {
            Ok(PinOutcome::Changed(_) | PinOutcome::Unchanged) => {
                info!(room_id = %room_id, "The weekly overview is pinned");
                state.week.pinned(room_id, event).await;
            }
            Ok(PinOutcome::Forbidden) => {
                if state.pin_refusals.note(room_id, event) {
                    warn!(room_id = %room_id, "The room does not let the bot pin (it needs the power level for m.room.pinned_events): the weekly overview stays unpinned");
                } else {
                    debug!(room_id = %room_id, "The room does not let the bot pin");
                }
            }
            Err(e) => {
                warn!(room_id = %room_id, "Could not pin the weekly overview, trying again at the next look: {e}")
            }
        }
    }
}
