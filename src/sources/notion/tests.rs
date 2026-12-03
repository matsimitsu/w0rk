use serde_json::json;

use super::*;
use crate::config::Config;
use crate::exec::testing::FakeRunner;

const ME: &str = "3ffd872b-594c-8120-b757-00028ee1d9fd";
const JO: &str = "407d872b-594c-81fd-8605-0002c4adf567";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-03T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn config(toml: &str) -> NotionConfig {
    // Fixtures write `[[assigned]]` for short; in the real file it sits under `source.notion`.
    let toml = toml.replace("[[", "[[source.notion.");
    Config::parse(&format!("[source.notion]\n{toml}"))
        .unwrap()
        .source
        .notion
        .unwrap()
}

fn source(toml: &str) -> NotionSource {
    NotionSource::new(config(toml)).with_clock(now)
}

/// A personal token: a bot owned by you.
fn me_json() -> String {
    json!({"id": "bot-1", "type": "bot", "name": "Notion CLI",
           "bot": {"owner": {"type": "user", "user": {"id": ME, "object": "user", "name": "robert"}}}})
    .to_string()
}

fn person(id: &str, name: &str) -> Value {
    json!({"object": "user", "id": id, "name": name})
}

fn page(id: &str, title: &str, edited: &str, editor: &str, props: Value) -> Value {
    let mut properties = json!({
        "Name": {"type": "title", "title": [{"plain_text": title}]},
    });
    if let Value::Object(extra) = props {
        properties.as_object_mut().unwrap().extend(extra);
    }
    json!({
        "object": "page", "id": id, "url": format!("https://app.notion.com/p/{id}"),
        "last_edited_time": edited, "last_edited_by": {"object": "user", "id": editor},
        "parent": {"type": "data_source_id", "data_source_id": "ds-parent"},
        "properties": properties,
    })
}

fn listing(pages: &[Value]) -> String {
    json!({"object": "list", "results": pages, "has_more": false}).to_string()
}

fn data_source(title: &str) -> String {
    json!({"object": "data_source", "title": [{"plain_text": title}]}).to_string()
}

fn markdown(text: &str) -> String {
    json!({"object": "page_markdown", "markdown": text}).to_string()
}

fn ds(id: &str) -> DataSourceId {
    DataSourceId::from(id)
}

fn page_id(id: &str) -> NotionPageId {
    NotionPageId::from(id)
}

fn kinds(items: &[Item]) -> Vec<(&str, &str)> {
    items
        .iter()
        .map(|i| (i.kind.as_str(), i.title.as_str()))
        .collect()
}

const ROADMAP: &str = r#"
mentions = false
[[assigned]]
data_source = "roadmap"
people = ["Owner", "Lead"]
exclude_status = ["Done"]
"#;

fn roadmap_pages() -> String {
    let owned = |id, title, status| {
        page(
            id,
            title,
            "2026-11-25T11:18:00.000Z",
            JO,
            json!({
                "Owner": {"type": "people", "people": [person(ME, "robert"), person(JO, "Jeroen van Baarsen")]},
                "Lead": {"type": "people", "people": []},
                "Status": {"type": "status", "status": {"name": status}},
            }),
        )
    };
    listing(&[
        owned("p1", "Increment 3: Read cutover", "In progress"),
        owned("p2", "Increment 0: Spike", "Done"),
    ])
}

#[tokio::test]
async fn assigned_rows_carry_role_status_and_editor_and_skip_excluded_states() {
    let src = source(ROADMAP);
    let cfg = &src.config.assigned[0];
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(
            NotionSource::assigned_spec(cfg, &NotionUserId::from(ME)),
            &roadmap_pages(),
        )
        .respond(
            api::data_source_spec(&ds("roadmap")),
            &data_source("Roadmap & Design Intake"),
        );

    let items = src.fetch(&cli).await.unwrap();

    assert_eq!(kinds(&items), [(ASSIGNED, "Increment 3: Read cutover")]);
    let item = &items[0];
    assert_eq!(item.id.as_str(), "notion:p1");
    assert_eq!(item.attrs["roles"], json!(["Owner"]));
    assert_eq!(item.attrs["status"], "In progress");
    assert_eq!(item.attrs["database"], "Roadmap & Design Intake");
    assert_eq!(
        item.attrs["editor_name"], "Jeroen van Baarsen",
        "learned from the people property, since users can't be listed"
    );
    assert_eq!(
        item.fingerprint.as_str(),
        "In progress|2026-11-25T11:18:00+00:00"
    );
}

#[tokio::test]
async fn assigned_queries_any_of_the_people_properties() {
    let spec = NotionSource::assigned_spec(&config(ROADMAP).assigned[0], &NotionUserId::from(ME))
        .to_string();
    assert!(spec.starts_with("ntn api /v1/data_sources/roadmap/query -d "));
    assert!(
        spec.contains(
            r#"{"people":{"contains":"3ffd872b-594c-8120-b757-00028ee1d9fd"},"property":"Owner"}"#
        ),
        "{spec}"
    );
    assert!(spec.contains(r#""property":"Lead""#));
}

const DEV_CALL: &str = r#"
mentions = false
[[weekly]]
name = "dev-call"
data_source = "calls"
date_property = "Date"
"#;

#[tokio::test]
async fn weekly_page_is_the_latest_row_not_in_the_future() {
    let src = source(DEV_CALL);
    let call = page(
        "call-30",
        "Nov 30, 2026",
        "2026-11-30T10:32:00.000Z",
        ME,
        json!({"Date": {"type": "date", "date": {"start": "2026-11-30", "end": null}}}),
    );
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(src.current_spec(&src.config.weekly[0]), &listing(&[call]));

    let items = src.fetch(&cli).await.unwrap();

    assert_eq!(kinds(&items), [(WEEKLY, "Nov 30, 2026")]);
    assert_eq!(items[0].id.as_str(), "notion:weekly:dev-call");
    assert_eq!(items[0].attrs["state"], "page");
    assert_eq!(items[0].fingerprint.as_str(), "call-30");
    assert!(
        src.current_spec(&src.config.weekly[0])
            .to_string()
            .contains(r#""on_or_before":"2026-12-03""#)
    );
}

const MY_UPDATE: &str = r#"
mentions = false
[[weekly]]
name = "my-update"
data_source = "weeks"
date_property = "Week"
row = { inline_database = "Updates", title_property = "Dev", equals = "Robert" }
"#;

const WEEK_MD: &str = r#"<database url="https://app.notion.com/p/2496" inline="true" data-source-url="collection://updates-49">Updates</database>"#;

fn my_update(row_md: &str) -> (NotionSource, FakeRunner) {
    let src = source(MY_UPDATE);
    let cfg = &src.config.weekly[0];
    let week = page(
        "week-49",
        "Week ending 4 Dec 2026",
        "2026-11-30T08:00:00.000Z",
        JO,
        json!({"Week": {"type": "date", "date": {"start": "2026-11-30", "end": "2026-12-04"}}}),
    );
    let row = page(
        "row-robert",
        "Robert",
        "2026-12-01T12:34:00.000Z",
        ME,
        json!({}),
    );
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(src.current_spec(cfg), &listing(&[week]))
        .respond(api::markdown_spec(&page_id("week-49")), &markdown(WEEK_MD))
        .respond(
            NotionSource::row_spec(&ds("updates-49"), cfg.row.as_ref().unwrap()),
            &listing(&[row]),
        )
        .respond(
            api::markdown_spec(&page_id("row-robert")),
            &markdown(row_md),
        );
    (src, cli)
}

#[tokio::test]
async fn an_unwritten_weekly_update_is_todo_and_due_at_the_end_of_the_week() {
    let (src, cli) = my_update("### This week\n-\n### Next week\n-\n### GitHub\n<table></table>");

    let items = src.fetch(&cli).await.unwrap();

    assert_eq!(kinds(&items), [(WEEKLY, "Week ending 4 Dec 2026 · Robert")]);
    let item = &items[0];
    assert_eq!(item.attrs["state"], "todo");
    assert_eq!(item.attrs["due"], "2026-12-04");
    assert_eq!(item.url, "https://app.notion.com/p/row-robert");
    assert_eq!(item.fingerprint.as_str(), "row-robert|todo");
    assert_eq!(
        item.attrs["sections"],
        json!([{"heading": "This week", "filled": 0}, {"heading": "Next week", "filled": 0}])
    );
}

#[tokio::test]
async fn writing_bullets_flips_the_update_to_written() {
    let (src, cli) = my_update("### This week\n- Shipped regions\n### Next week\n-");
    let item = &src.fetch(&cli).await.unwrap()[0];
    assert_eq!(item.attrs["state"], "written");
    assert_eq!(item.fingerprint.as_str(), "row-robert|written");
}

#[tokio::test]
async fn a_week_page_without_the_table_shows_up_as_missing_rather_than_vanishing() {
    let (src, _) = my_update("");
    let cfg = &src.config.weekly[0];
    let week = page(
        "week-49",
        "Week ending 4 Dec 2026",
        "2026-11-30T08:00:00.000Z",
        JO,
        json!({}),
    );
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(src.current_spec(cfg), &listing(&[week]))
        .respond(
            api::markdown_spec(&page_id("week-49")),
            &markdown("just text"),
        );

    let item = &src.fetch(&cli).await.unwrap()[0];

    assert_eq!(item.attrs["state"], "missing");
    assert_eq!(item.url, "https://app.notion.com/p/week-49");
}

#[tokio::test]
async fn no_current_week_means_no_item() {
    let src = source(DEV_CALL);
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(src.current_spec(&src.config.weekly[0]), &listing(&[]));
    assert!(src.fetch(&cli).await.unwrap().is_empty());
}

fn mention_md() -> String {
    format!(
        "# Discussion\n- Can <mention-user url=\"user://{ME}/robert@example.com\">robert</mention-user> check regions?\n- <mention-user url=\"user://{JO}/jo@example.com\">Jo</mention-user> agrees"
    )
}

#[tokio::test]
async fn mentions_are_found_in_recent_pages_and_only_rescanned_after_an_edit() {
    let src = source("");
    let recent = listing(&[
        page("m1", "Regions", "2026-12-02T09:00:00.000Z", JO, json!({})),
        page("quiet", "Notes", "2026-12-01T09:00:00.000Z", JO, json!({})),
        page("old", "Ancient", "2026-10-01T09:00:00.000Z", JO, json!({})),
    ]);
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(api::recent_pages_spec(), &recent)
        .respond(api::markdown_spec(&page_id("m1")), &markdown(&mention_md()))
        .respond(api::markdown_spec(&page_id("quiet")), &markdown("nothing"))
        .respond(
            api::data_source_spec(&ds("ds-parent")),
            &data_source("Discussions"),
        );

    let items = src.fetch(&cli).await.unwrap();

    assert_eq!(kinds(&items), [(MENTION, "Regions")]);
    let item = &items[0];
    assert_eq!(
        item.attrs["snippets"],
        json!(["Can @robert check regions?"])
    );
    assert_eq!(item.attrs["database"], "Discussions");
    assert_eq!(
        item.attrs["editor_name"], "Jo",
        "learned from the mention markup"
    );
    let scans = |cli: &FakeRunner| {
        cli.calls()
            .iter()
            .filter(|c| c.to_string().ends_with("/markdown"))
            .count()
    };
    assert_eq!(scans(&cli), 2, "the page older than the window is not read");

    src.fetch(&cli).await.unwrap();
    assert_eq!(scans(&cli), 2, "unchanged pages come from the cache");
}

#[tokio::test]
async fn an_unreadable_page_does_not_fail_the_poll() {
    let src = source("");
    let recent = listing(&[page(
        "m1",
        "Regions",
        "2026-12-02T09:00:00.000Z",
        JO,
        json!({}),
    )]);
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(api::recent_pages_spec(), &recent);
    assert!(src.fetch(&cli).await.unwrap().is_empty());
}

const FEED: &str = r#"
mentions = false
[[assigned]]
data_source = "roadmap"
people = ["Owner"]
[[feed]]
data_source = "roadmap"
label = "Roadmap"
days = 3
"#;

#[tokio::test]
async fn the_feed_skips_your_own_edits_and_pages_already_listed() {
    let src = source(FEED);
    let mine = page(
        "p1",
        "Read cutover",
        "2026-12-02T10:00:00.000Z",
        JO,
        json!({"Owner": {"type": "people", "people": [person(ME, "robert")]}}),
    );
    let feed = listing(&[
        mine.clone(),
        page("p2", "Pods tab", "2026-12-02T14:49:00.000Z", JO, json!({})),
        page(
            "p3",
            "My own edit",
            "2026-12-02T15:00:00.000Z",
            ME,
            json!({}),
        ),
    ]);
    let cli = FakeRunner::new()
        .respond(api::me_spec(), &me_json())
        .respond(
            NotionSource::assigned_spec(&src.config.assigned[0], &NotionUserId::from(ME)),
            &listing(&[mine]),
        )
        .respond(src.feed_spec(&src.config.feed[0]), &feed)
        .respond(
            api::data_source_spec(&ds("roadmap")),
            &data_source("Roadmap & Design Intake"),
        );

    let items = src.fetch(&cli).await.unwrap();

    assert_eq!(
        kinds(&items),
        [(ASSIGNED, "Read cutover"), (ACTIVITY, "Pods tab")]
    );
    assert_eq!(items[1].fingerprint.as_str(), "2026-12-02T14:49:00+00:00");
    assert_eq!(items[0].attrs["database"], "Roadmap & Design Intake");
    assert_eq!(
        items[1].attrs["database"], "Roadmap",
        "the configured label wins"
    );
    assert!(
        src.feed_spec(&src.config.feed[0])
            .to_string()
            .contains(r#""on_or_after":"2026-11-30T12:00:00+00:00""#)
    );
}

#[tokio::test]
async fn your_user_id_is_looked_up_once() {
    let src = source("mentions = false");
    let cli = FakeRunner::new().respond(api::me_spec(), &me_json());
    src.fetch(&cli).await.unwrap();
    src.fetch(&cli).await.unwrap();
    assert_eq!(cli.calls().len(), 1);
}

#[tokio::test]
async fn a_token_without_a_person_is_an_error() {
    let src = source("mentions = false");
    let bot =
        json!({"id": "b", "type": "bot", "bot": {"owner": {"type": "workspace"}}}).to_string();
    let cli = FakeRunner::new().respond(api::me_spec(), &bot);
    assert!(matches!(
        src.fetch(&cli).await,
        Err(SourceError::NoNotionUser)
    ));
}

#[tokio::test]
async fn cli_failure_is_an_error_not_an_empty_list() {
    let src = source(ROADMAP);
    let cli = FakeRunner::new().respond(api::me_spec(), &me_json());
    assert!(src.fetch(&cli).await.is_err());
}

#[test]
fn fingerprints_hash_stably() {
    assert_eq!(stable_hash("a"), "af63dc4c8601ec8c");
}
