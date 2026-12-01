//! What reaches the calendar commands and what they answer, against the mock homeserver.

use super::*;
use mxbot_common::{
    matrix_sdk::ruma::{
        event_id, events::room::message::RoomMessageEventContentWithoutRelation,
        events::AnySyncTimelineEvent, serde::Raw, MilliSecondsSinceUnixEpoch, RoomId,
        TransactionId, UserId,
    },
    testing::{deliver, events, security, Homeserver},
};

const HOUSE: &str = "!calendar:example.org";
const ELSEWHERE: &str = "!elsewhere:example.org";
const ADMIN_DM: &str = "!admin-dm:example.org";
const ADMIN: &str = "@admin:example.org";
const ALICE: &str = "@alice:example.org";

struct Calendar {
    server: Homeserver,
    state: BotState,
    inbound: mxbot_common::dispatch::Inbound,
    store: PathBuf,
}

impl Drop for Calendar {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.store);
    }
}

fn room(id: &str) -> &RoomId {
    <&RoomId>::try_from(id).unwrap()
}

/// The bot in a room, another room and an admin's direct chat, without calendar sources,
/// receiving as `main` does.
async fn calendar_bot() -> Calendar {
    let server = Homeserver::new().await;
    let store = std::env::temp_dir().join(format!("calendar-inbound-{}", TransactionId::new()));
    let bot = server
        .start_bot(
            &store,
            &security(
                "admin_users = [\"@admin:example.org\"]\nallowed_rooms = \"all\"\n[admin_dm]\nrequire_encryption = false",
            ),
        )
        .await
        .unwrap();
    server.join(&bot, room(HOUSE)).await;
    server.join(&bot, room(ELSEWHERE)).await;
    server
        .admin_dm(&bot, room(ADMIN_DM), &UserId::parse(ADMIN).unwrap())
        .await;
    server.accept_sends().await;
    let config: CalendarConfig = toml::from_str("sources = []").unwrap();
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
        send_for: SEND_FOR,
        pin_refusals: pinning::Refusals::default(),
    };
    let inbound = inbound(&state).start().await.unwrap();
    Calendar {
        server,
        state,
        inbound,
        store,
    }
}

impl Calendar {
    /// `events` in `room`, one sync, handled.
    async fn deliver(&self, room_id: &str, events: Vec<Raw<AnySyncTimelineEvent>>) {
        deliver(
            self.server.server(),
            &self.state.bot.client,
            &self.inbound,
            room(room_id),
            events,
        )
        .await;
    }

    /// What the bot sent, as (room, first line), in order.
    async fn sent(&self) -> Vec<(String, String)> {
        self.server
            .sent()
            .await
            .into_iter()
            .map(|sent| (sent.room.to_string(), sent.first_line().to_owned()))
            .collect()
    }
}

fn from(
    room_id: &str,
    sender: &str,
) -> mxbot_common::testing::sdk_test::event_factory::EventFactory {
    events(room(room_id), &UserId::parse(sender).unwrap())
}

fn line(room: &str, first: &str) -> (String, String) {
    (room.to_owned(), first.to_owned())
}

const HELP: &str = "📅 Calendar";

#[tokio::test]
async fn what_the_calendar_answers_and_what_not() {
    let calendar = calendar_bot().await;
    let own = calendar.state.bot.user_id.to_string();
    let alice = from(HOUSE, ALICE);
    let two_days_ago = from(HOUSE, ALICE)
        .server_ts(u64::from(MilliSecondsSinceUnixEpoch::now().0) - 2 * 24 * 3600 * 1000);
    calendar
        .deliver(
            HOUSE,
            vec![
                alice
                    .text_msg("!calendar")
                    .event_id(event_id!("$help"))
                    .into_raw_sync(),
                alice
                    .text_msg("!cal")
                    .event_id(event_id!("$short"))
                    .into_raw_sync(),
                alice
                    .text_msg("!CAL please")
                    .event_id(event_id!("$loud"))
                    .into_raw_sync(),
                alice
                    .text_msg("  !calendar")
                    .event_id(event_id!("$spaced"))
                    .into_raw_sync(),
                from(HOUSE, &own)
                    .text_msg("!cal")
                    .event_id(event_id!("$own"))
                    .into_raw_sync(),
                alice
                    .text_msg("* !cal")
                    .edit(
                        event_id!("$help"),
                        RoomMessageEventContentWithoutRelation::text_plain("!cal"),
                    )
                    .event_id(event_id!("$edit"))
                    .into_raw_sync(),
                alice
                    .text_msg("> <@bob:example.org> !cal\n\n!cal")
                    .event_id(event_id!("$reply"))
                    .into_raw_sync(),
                alice
                    .notice("!cal")
                    .event_id(event_id!("$notice"))
                    .into_raw_sync(),
                alice
                    .text_msg("!calendars")
                    .event_id(event_id!("$other"))
                    .into_raw_sync(),
                alice
                    .text_msg("!")
                    .event_id(event_id!("$bang"))
                    .into_raw_sync(),
                alice
                    .reaction(event_id!("$help"), "👍")
                    .event_id(event_id!("$tap"))
                    .into_raw_sync(),
                two_days_ago
                    .text_msg("!cal")
                    .event_id(event_id!("$old"))
                    .into_raw_sync(),
            ],
        )
        .await;
    assert_eq!(
        calendar.sent().await,
        [
            line(HOUSE, HELP),
            line(HOUSE, HELP),
            line(HOUSE, HELP),
            line(HOUSE, HELP),
            line(HOUSE, HELP),
        ]
    );

    // each summary command answers once
    calendar
        .deliver(
            HOUSE,
            vec![
                alice
                    .text_msg("!today")
                    .event_id(event_id!("$today"))
                    .into_raw_sync(),
                alice
                    .text_msg("!Week")
                    .event_id(event_id!("$week"))
                    .into_raw_sync(),
                alice
                    .text_msg("!month")
                    .event_id(event_id!("$month"))
                    .into_raw_sync(),
                alice
                    .text_msg("!next one")
                    .event_id(event_id!("$next"))
                    .into_raw_sync(),
            ],
        )
        .await;
    assert_eq!(calendar.sent().await.len(), 9);

    // any room the bot is in, an admin's direct chat too
    calendar
        .deliver(
            ELSEWHERE,
            vec![from(ELSEWHERE, ALICE)
                .text_msg("!cal")
                .event_id(event_id!("$else"))
                .into_raw_sync()],
        )
        .await;
    calendar
        .deliver(
            ADMIN_DM,
            vec![
                from(ADMIN_DM, ADMIN)
                    .text_msg("!cal")
                    .event_id(event_id!("$dm"))
                    .into_raw_sync(),
                from(ADMIN_DM, ADMIN)
                    .text_msg("!admin status")
                    .event_id(event_id!("$console"))
                    .into_raw_sync(),
                from(ADMIN_DM, ALICE)
                    .text_msg("!cal")
                    .event_id(event_id!("$guest"))
                    .into_raw_sync(),
            ],
        )
        .await;
    assert_eq!(
        calendar.sent().await[9..],
        [
            line(ELSEWHERE, HELP),
            line(ADMIN_DM, HELP),
            line(ADMIN_DM, "🤖 test-bot 0.0.0"),
            line(ADMIN_DM, HELP),
        ]
    );
}

#[tokio::test]
async fn a_command_the_server_sends_twice_is_answered_once() {
    let calendar = calendar_bot().await;
    let asked = || {
        from(HOUSE, ALICE)
            .text_msg("!cal")
            .event_id(event_id!("$asked"))
            .into_raw_sync()
    };
    calendar.deliver(HOUSE, vec![asked()]).await;
    calendar.deliver(HOUSE, vec![asked()]).await;
    assert_eq!(calendar.sent().await, [line(HOUSE, HELP)]);
}

/// The week update looks at the week once at the start, reports it, expects a look every half
/// hour, and does not look again before then.
#[tokio::test]
async fn the_week_update_looks_at_the_start_and_then_every_half_hour() {
    use mxbot_common::supervise::{report, snapshot};
    let calendar = calendar_bot().await;
    let name = "week update loop under test";
    let task = tokio::spawn(update_loop(calendar.state.clone(), report(name)));
    let status = || snapshot().into_iter().find(|t| t.name == name).unwrap();
    for _ in 0..100 {
        if status().ok_total + status().idle_total > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    task.abort();
    let t = status();
    assert_eq!((t.ok_total + t.idle_total, t.failed_total), (1, 0));
    assert_eq!(t.expected, Some(std::time::Duration::from_secs(30 * 60)));
    assert_eq!(t.next_due, None);
    assert!(calendar.sent().await.is_empty());
}

/// A weekly overview that comes out while an update check loads the calendars: its snapshot
/// stays, the check does not put one from the week before back over it (after which no change
/// would be reported until the next overview).
#[tokio::test]
async fn an_overview_set_while_an_update_check_loads_is_kept() {
    let calendar = calendar_bot().await;
    // a calendar with one event on Thursday, slow to answer
    let source = mxbot_common::testing::wiremock::MockServer::start().await;
    mxbot_common::testing::wiremock::Mock::given(
        mxbot_common::testing::wiremock::matchers::method("GET"),
    )
    .respond_with(
        mxbot_common::testing::wiremock::ResponseTemplate::new(200)
            .set_body_string(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:plenum\r\n\
                     DTSTART:20261203T190000\r\nDTEND:20261203T210000\r\nSUMMARY:Plenum\r\n\
                     END:VEVENT\r\nEND:VCALENDAR\r\n",
            )
            .set_delay(std::time::Duration::from_millis(600)),
    )
    .mount(&source)
    .await;
    let config: CalendarConfig = toml::from_str(&format!(
        "[[sources]]\nics_url = \"{}/house.ics\"\n[weekly]\nenabled = true",
        source.uri()
    ))
    .unwrap();
    let state = BotState {
        schedule: Settings::load(
            calendar.store.join("settings.json"),
            Schedule::from_config(&config),
        )
        .await
        .unwrap(),
        config,
        ..calendar.state.clone()
    };
    let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
    let week_of = |posted: &str| {
        update::WeekSnapshot::of(
            &[],
            NaiveDate::from_ymd_opt(2026, 12, 6).unwrap(),
            at(posted),
            true,
        )
    };
    // the overview of Monday showed nothing; Wednesday noon a check finds the plenum
    state.week.set(week_of("2026-11-30 08:00")).await;
    let check = tokio::spawn({
        let state = state.clone();
        async move { check_week_update(&state, at("2026-12-02 12:00")).await }
    });
    // meanwhile a new overview is out
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let overview = week_of("2026-12-02 12:00");
    state.week.set(overview.clone()).await;
    check.await.unwrap();
    assert_eq!(state.week.get(), Some(overview));

    // without an overview in between, what the check found is the week's snapshot
    state.week.set(week_of("2026-11-30 08:00")).await;
    check_week_update(&state, at("2026-12-02 13:00")).await;
    let kept = state.week.get().unwrap();
    assert_eq!(
        (
            kept.posted_at,
            kept.events.keys().map(String::as_str).collect::<Vec<_>>()
        ),
        (at("2026-12-02 13:00"), vec!["plenum"])
    );
}
