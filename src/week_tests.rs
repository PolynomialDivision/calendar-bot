//! The weekly overview and what follows when its week changes, against the mock homeserver and
//! a calendar served over HTTP.

use std::sync::{Arc, Mutex as StdMutex};

use super::*;
use mxbot_common::matrix_sdk::ruma::exports::serde_json::{json, Value};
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
struct Ics(Arc<StdMutex<Vec<(&'static str, &'static str, &'static str)>>>);

impl Ics {
    fn set(&self, events: &[(&'static str, &'static str, &'static str)]) {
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
async fn today_a_changed_week_is_posted_again_as_a_message_of_its_own() {
    let week = week_bot("").await;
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
    assert!(week.server.requests_to("pinned_events").await.is_empty());
    assert_eq!(
        check_week_update(&week.state, at("2026-12-01 14:00")).await,
        Check::Idle
    );
    assert_eq!(week.messages().await.len(), 2);
}
