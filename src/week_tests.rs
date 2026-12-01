//! The weekly overview and what follows when its week changes, against the mock homeserver and
//! a calendar served over HTTP.

use std::sync::{Arc, Mutex as StdMutex};

use super::*;
use mxbot_common::matrix_sdk::ruma::exports::serde_json::{self, json, Value};
use mxbot_common::{
    matrix_sdk::ruma::{RoomId, TransactionId},
    testing::{security, wiremock, Homeserver, Sent},
};

const HOUSE: &str = "!calendar:example.org";

fn room(id: &str) -> &RoomId {
    <&RoomId>::try_from(id).unwrap()
}

fn at(s: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
}

/// A calendar whose events the test changes: `(uid, title, start)`, each two hours long.
#[derive(Clone, Default)]
struct Ics(Arc<StdMutex<Vec<Event>>>);

/// `(uid, title, start)` of an event the test serves.
type Event = (&'static str, &'static str, &'static str);

impl Ics {
    fn set(&self, events: &[Event]) {
        *self.0.lock().unwrap() = events.to_vec();
    }
}

impl wiremock::Respond for Ics {
    fn respond(&self, _: &wiremock::Request) -> wiremock::ResponseTemplate {
        let mut ics = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n");
        for (uid, title, start) in self.0.lock().unwrap().iter() {
            let starts = NaiveDateTime::parse_from_str(start, "%Y-%m-%d %H:%M").unwrap();
            let ends = starts + Duration::hours(2);
            ics.push_str(&format!(
                "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{}\r\nDTEND:{}\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n",
                starts.format("%Y%m%dT%H%M%S"),
                ends.format("%Y%m%dT%H%M%S"),
            ));
        }
        ics.push_str("END:VCALENDAR\r\n");
        wiremock::ResponseTemplate::new(200).set_body_string(ics)
    }
}

struct Week {
    server: Homeserver,
    state: BotState,
    ics: Ics,
    _source: wiremock::MockServer,
    store: PathBuf,
}

impl Drop for Week {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.store);
    }
}

/// The bot in the house room with a weekly overview on Mondays and `weekly` (more of the
/// `[weekly]` table), its calendar served by the test; sends are accepted, and the bot's own
/// messages are served back as sent.
async fn week_bot(weekly: &str) -> Week {
    let server = Homeserver::new().await;
    let store = std::env::temp_dir().join(format!("calendar-week-{}", TransactionId::new()));
    let bot = server
        .start_bot(&store, &security("allowed_rooms = \"all\""))
        .await
        .unwrap();
    server.join(&bot, room(HOUSE)).await;
    server.accept_sends().await;
    server.serves_what_it_made().await;
    let source = wiremock::MockServer::start().await;
    let ics = Ics::default();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ics.clone())
        .mount(&source)
        .await;
    let config: CalendarConfig = toml::from_str(&format!(
        "[[sources]]\nics_url = \"{}/house.ics\"\n[weekly]\nenabled = true\n{weekly}",
        source.uri()
    ))
    .unwrap();
    let state = BotState {
        bot,
        http: reqwest::Client::new(),
        schedule: Settings::load(store.join("settings.json"), Schedule::from_config(&config))
            .await
            .unwrap(),
        config,
        zone: Zone::DEFAULT,
        posted: PostedStore::load(store.join("posted.json")).await.unwrap(),
        week: WeekStore::load(store.join("week.json")).await.unwrap(),
        send_for: TokioDuration::ZERO,
        pin_refusals: pinning::Refusals::default(),
    };
    Week {
        server,
        state,
        ics,
        _source: source,
        store,
    }
}

impl Week {
    /// The weekly overview of `today` as its scheduled run posts it at 07:00.
    async fn overview(&self, today: &str) -> Outcome {
        let now = at(&format!("{today} 07:00"));
        let run = Run {
            today: now.date(),
            now,
            key: format!("calendar-bot:weekly:{today}"),
            deadline: Instant::now(),
        };
        check_and_post(&self.state, Summary::Weekly, false, &run).await
    }

    /// The bot's messages (no reactions, no redactions), oldest first.
    async fn messages(&self) -> Vec<Sent> {
        self.server
            .sent()
            .await
            .into_iter()
            .filter(|s| s.event_type == "m.room.message")
            .collect()
    }
}

/// Monday 30 Nov: a plenum on Thursday, a party on Saturday, a repair on Sunday.
const MONDAY: &[(&str, &str, &str)] = &[
    ("plenum", "Plenum", "2026-12-03 19:00"),
    ("party", "Party", "2026-12-05 20:00"),
    ("repair", "Repair", "2026-12-06 09:00"),
];

/// Tuesday: the plenum moved to Friday, the party was called off, the repair moved to next week,
/// a film night was added on Wednesday.
const TUESDAY: &[(&str, &str, &str)] = &[
    ("film", "Film night", "2026-12-02 20:00"),
    ("plenum", "Plenum", "2026-12-04 19:00"),
    ("repair", "Repair", "2026-12-09 09:00"),
];

const OVERVIEW: &str = "📆 Next 7 days · 30 Nov to 6 Dec\n\
    🔹 Thu 3 Dec\n• 19:00–21:00 Plenum\n\n\
    🔹 Sat 5 Dec\n• 20:00–22:00 Party\n\n\
    🔹 Sun 6 Dec\n• 09:00–11:00 Repair";

/// What the bot posts today when the week changed: the rest of the week again, as a message of
/// its own.
const UPDATE: &str = "🔄 Calendar update · 1 Dec to 6 Dec\n\
    🔹 Wed 2 Dec · tomorrow\n• 🆕 20:00–22:00 Film night\n\n\
    🔹 Fri 4 Dec\n• 📅 19:00–21:00 Plenum (was Thu 3 Dec 19:00)\n\n\
    ❌ Cancelled\n• Sat 5 Dec 20:00 Party\n\n\
    📅 Moved to another week\n• Sun 6 Dec 09:00 Repair → Wed 9 Dec 09:00";

#[tokio::test]
async fn switched_off_a_changed_week_is_posted_again_as_a_message_of_its_own() {
    let week = week_bot("edit_overview = false\npin = false").await;
    week.server.keeps_pins().await;
    week.ics.set(MONDAY);
    assert_eq!(week.overview("2026-11-30").await, Outcome::Done);
    week.ics.set(TUESDAY);
    let check = check_week_update(&week.state, at("2026-12-01 12:00")).await;
    assert_eq!(check, Check::Done);

    let sent = week.messages().await;
    let bodies: Vec<&str> = sent.iter().map(Sent::body).collect();
    assert_eq!(bodies, [OVERVIEW, UPDATE]);
    for message in &sent {
        assert_eq!(message.room.as_str(), HOUSE);
        assert_eq!(message.content["msgtype"], "m.text");
        assert_eq!(message.content["m.mentions"], json!({}));
        assert_eq!(message.content["m.relates_to"], Value::Null);
    }
    // nothing else (no pins, no edits), and the same change is not told again
    pinning::keep_pinned(&week.state).await;
    assert!(week.server.requests_to("pinned_events").await.is_empty());
    assert_eq!(
        check_week_update(&week.state, at("2026-12-01 14:00")).await,
        Check::Idle
    );
    assert_eq!(week.messages().await.len(), 2);
}

/// The whole week as it is on Tuesday: the overview's text after the change.
const OVERVIEW_TUESDAY: &str = "📆 Next 7 days · 30 Nov to 6 Dec\n\
    🔹 Wed 2 Dec\n• 20:00–22:00 Film night\n\n\
    🔹 Fri 4 Dec\n• 19:00–21:00 Plenum";

/// What changed on Tuesday, in the overview's thread.
const CHANGES: &str = "🔄 Calendar update\n\
    🆕 Wed 2 Dec 20:00 Film night\n\
    📅 Fri 4 Dec 19:00 Plenum (was Thu 3 Dec 19:00)\n\
    ❌ Sat 5 Dec 20:00 Party\n\
    📅 Sun 6 Dec 09:00 Repair → Wed 9 Dec 09:00";

/// The edits of `overview` among `sent`, as (new text, outer mentions, inner mentions).
fn edits_of(sent: &[Sent], overview: &str) -> Vec<(String, Value, Value)> {
    sent.iter()
        .filter(|s| s.rel_type() == Some("m.replace") && s.relates_to() == Some(overview))
        .map(|s| {
            let new = &s.content["m.new_content"];
            (
                new["body"].as_str().unwrap_or_default().to_owned(),
                s.content["m.mentions"].clone(),
                new["m.mentions"].clone(),
            )
        })
        .collect()
}

/// The messages in the thread of `overview` among `sent`.
fn in_thread_of<'a>(sent: &'a [Sent], overview: &str) -> Vec<&'a Sent> {
    sent.iter()
        .filter(|s| s.rel_type() == Some("m.thread") && s.relates_to() == Some(overview))
        .collect()
}

/// The transaction IDs of the bot's message sends whose body `is`, in order (tries included).
async fn transactions(week: &Week, is: impl Fn(&Value) -> bool) -> Vec<String> {
    week.server
        .requests_to("/send/m.room.message/")
        .await
        .into_iter()
        .filter(|r| is(&serde_json::from_slice(&r.body).unwrap_or_default()))
        .map(|r| r.url.path().rsplit('/').next().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_changed_week_edits_the_overview_quietly_and_tells_each_change_once_in_its_thread() {
    let week = week_bot("").await;
    let pins = week.server.keeps_pins().await;
    week.ics.set(MONDAY);
    assert_eq!(week.overview("2026-11-30").await, Outcome::Done);
    assert_eq!(week.messages().await[0].body(), OVERVIEW);
    let id = "$sent-1";
    assert_eq!(pins.in_room(room(HOUSE)), [id]);

    week.ics.set(TUESDAY);
    let check = check_week_update(&week.state, at("2026-12-01 12:00")).await;
    assert_eq!(check, Check::Done);
    let sent = week.messages().await;
    assert_eq!(sent.len(), 3, "the overview, its edit, one note");
    assert_eq!(
        edits_of(&sent, id),
        [(OVERVIEW_TUESDAY.to_owned(), json!({}), json!({}))]
    );
    let notes = in_thread_of(&sent, id);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].body(), CHANGES);
    assert_eq!(notes[0].content["msgtype"], "m.text");
    assert_eq!(notes[0].content["m.mentions"], json!({}));
    assert_eq!(notes[0].in_reply_to(), Some(id));
    assert!(notes[0].content["formatted_body"]
        .as_str()
        .unwrap()
        .contains("❌ Sat 5 Dec 20:00 <strong>Party</strong>"));

    // the same change is not told again; a new one is, alone
    assert_eq!(
        check_week_update(&week.state, at("2026-12-01 15:00")).await,
        Check::Idle
    );
    assert_eq!(week.messages().await.len(), 3);
    week.ics.set(&TUESDAY[1..]);
    assert_eq!(
        check_week_update(&week.state, at("2026-12-01 16:00")).await,
        Check::Done
    );
    let sent = week.messages().await;
    assert_eq!(sent.len(), 5);
    assert_eq!(
        in_thread_of(&sent, id)[1].body(),
        "🔄 Calendar update\n❌ Wed 2 Dec 20:00 Film night"
    );
    assert_eq!(
        edits_of(&sent, id)[1].0,
        "📆 Next 7 days · 30 Nov to 6 Dec\n🔹 Fri 4 Dec\n• 19:00–21:00 Plenum"
    );
    pinning::keep_pinned(&week.state).await;
    assert_eq!(pins.in_room(room(HOUSE)), [id], "pinned once");
}

#[tokio::test]
async fn a_restart_between_noticing_and_telling_tells_once() {
    let week = week_bot("").await;
    week.server.keeps_pins().await;
    week.ics.set(MONDAY);
    week.overview("2026-11-30").await;
    week.ics.set(TUESDAY);
    // the edit goes out, the note does not (the homeserver went down), and the bot stops
    wiremock::Mock::given(wiremock::matchers::method("PUT"))
        .and(wiremock::matchers::body_partial_json(
            json!({"m.relates_to": {"rel_type": "m.thread"}}),
        ))
        .respond_with(mxbot_common::testing::matrix_error(503, "M_UNKNOWN"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(week.server.server().server())
        .await;
    let check = check_week_update(&week.state, at("2026-12-01 12:00")).await;
    assert!(matches!(check, Check::Failed(_)), "{check:?}");

    // started again: the same week, read from its file, looked at again
    let state = BotState {
        week: WeekStore::load(week.store.join("week.json")).await.unwrap(),
        pin_refusals: pinning::Refusals::default(),
        ..week.state.clone()
    };
    assert_eq!(
        check_week_update(&state, at("2026-12-01 12:30")).await,
        Check::Done
    );
    let is_edit = |b: &Value| b["m.relates_to"]["rel_type"] == "m.replace";
    let is_note = |b: &Value| b["m.relates_to"]["rel_type"] == "m.thread";
    let edits = transactions(&week, is_edit).await;
    let notes = transactions(&week, is_note).await;
    assert_eq!((edits.len(), notes.len()), (2, 2), "{edits:?} {notes:?}");
    assert!(
        edits[0] == edits[1] && notes[0] == notes[1],
        "one transaction each"
    );
    assert_eq!(
        check_week_update(&state, at("2026-12-01 14:00")).await,
        Check::Idle
    );
}

#[tokio::test]
async fn a_change_while_the_homeserver_is_away_is_told_once_it_is_back_and_pinned_then() {
    let week = week_bot("pin = false").await;
    let pins = week.server.keeps_pins().await;
    week.ics.set(MONDAY);
    week.overview("2026-11-30").await;
    week.state
        .schedule
        .store()
        .set("weekly_pin", "true")
        .await
        .unwrap();
    week.ics.set(TUESDAY);
    let away = week.server.away().await;
    away.set(true);
    let check = check_week_update(&week.state, at("2026-12-01 12:00")).await;
    assert!(matches!(check, Check::Failed(_)), "{check:?}");
    pinning::keep_pinned(&week.state).await;
    assert!(pins.in_room(room(HOUSE)).is_empty());

    away.set(false);
    assert_eq!(
        check_week_update(&week.state, at("2026-12-01 12:30")).await,
        Check::Done
    );
    pinning::keep_pinned(&week.state).await;
    let sent = week.messages().await;
    let edits = transactions(&week, |b| b["m.relates_to"]["rel_type"] == "m.replace").await;
    assert_eq!(edits_of(&sent, "$sent-1").len(), edits.len());
    assert!(edits.iter().all(|t| *t == edits[0]), "one transaction");
    let notes = transactions(&week, |b| b["m.relates_to"]["rel_type"] == "m.thread").await;
    assert_eq!(notes.len(), 1, "nothing in the thread before it was back");
    assert_eq!(pins.in_room(room(HOUSE)), ["$sent-1"]);
}

#[tokio::test]
async fn without_the_power_level_nothing_is_pinned_and_nothing_said() {
    let week = week_bot("").await;
    let pins = week.server.keeps_pins().await;
    pins.allow(false);
    week.ics.set(MONDAY);
    assert_eq!(week.overview("2026-11-30").await, Outcome::Done);
    pinning::keep_pinned(&week.state).await;
    assert!(pins.in_room(room(HOUSE)).is_empty());
    let writes = week.server.requests_to("pinned_events").await;
    let puts = writes.iter().filter(|r| r.method.as_str() == "PUT").count();
    assert_eq!(puts, 1, "asked once, not at every look");
    let bodies: Vec<String> = week
        .messages()
        .await
        .iter()
        .map(|s| s.body().to_owned())
        .collect();
    assert_eq!(bodies, [OVERVIEW]);
    assert!(week.state.week.get().unwrap().pinned.is_empty());
}

#[tokio::test]
async fn a_new_week_pins_its_overview_unpins_the_last_and_leaves_others_pins() {
    let week = week_bot("").await;
    let pins = week.server.keeps_pins().await;
    pins.set(room(HOUSE), &["$people"]);
    week.ics.set(MONDAY);
    week.overview("2026-11-30").await;
    assert_eq!(pins.in_room(room(HOUSE)), ["$people", "$sent-1"]);
    pins.set(room(HOUSE), &["$people", "$sent-1", "$later"]);

    week.ics.set(&[("next", "Next plenum", "2026-12-10 19:00")]);
    assert_eq!(week.overview("2026-12-07").await, Outcome::Done);
    assert_eq!(pins.in_room(room(HOUSE)), ["$people", "$later", "$sent-2"]);
    let snapshot = week.state.week.get().unwrap();
    assert_eq!(
        snapshot.pinned.get(HOUSE).map(String::as_str),
        Some("$sent-2")
    );
}

#[tokio::test]
async fn a_deleted_overview_gets_the_update_as_a_message_of_its_own() {
    let week = week_bot("").await;
    week.server.keeps_pins().await;
    week.ics.set(MONDAY);
    week.overview("2026-11-30").await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex(r"/event/(%24|\$)sent-1$"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "type": "m.room.message", "event_id": "$sent-1", "room_id": HOUSE,
            "sender": "@bot:example.org", "origin_server_ts": 1, "content": {},
            "unsigned": {"redacted_because": {"type": "m.room.redaction", "event_id": "$gone",
                "sender": "@alice:example.org", "origin_server_ts": 2, "redacts": "$sent-1",
                "content": {}}},
        })))
        .with_priority(1)
        .mount(week.server.server().server())
        .await;
    week.ics.set(TUESDAY);
    assert_eq!(
        check_week_update(&week.state, at("2026-12-01 12:00")).await,
        Check::Done
    );
    let sent = week.messages().await;
    let bodies: Vec<&str> = sent.iter().map(Sent::body).collect();
    assert_eq!(bodies, [OVERVIEW, UPDATE]);
    assert_eq!(sent[1].content["m.relates_to"], Value::Null);
}
