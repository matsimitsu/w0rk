//! The slice of Notion's public API w0rk reads, always through `ntn api` so output is JSON.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::exec::{CommandSpec, Program};
use crate::model::{DataSourceId, NotionPageId, NotionUserId, PropertyName};

fn ntn() -> CommandSpec {
    CommandSpec::new(Program::new("ntn")).arg("api")
}

pub fn me_spec() -> CommandSpec {
    ntn().arg("/v1/users/me")
}

pub fn data_source_spec(id: &DataSourceId) -> CommandSpec {
    ntn().arg(format!("/v1/data_sources/{id}"))
}

pub fn markdown_spec(id: &NotionPageId) -> CommandSpec {
    ntn().arg(format!("/v1/pages/{id}/markdown"))
}

/// `POST /v1/data_sources/{id}/query`; `ntn` infers the method from the body.
pub fn query_spec(id: &DataSourceId, body: &Value) -> CommandSpec {
    ntn()
        .arg(format!("/v1/data_sources/{id}/query"))
        .args(["-d".to_owned(), body.to_string()])
}

/// Every page you can see, most recently edited first.
pub fn recent_pages_spec() -> CommandSpec {
    let body = json!({
        "filter": {"property": "object", "value": "page"},
        "sort": {"direction": "descending", "timestamp": "last_edited_time"},
        "page_size": 100,
    });
    ntn()
        .arg("/v1/search")
        .args(["-d".to_owned(), body.to_string()])
}

pub fn newest_first() -> Value {
    json!([{"timestamp": "last_edited_time", "direction": "descending"}])
}

#[derive(Debug, Deserialize)]
pub struct User {
    pub id: NotionUserId,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub bot: Option<Bot>,
}

#[derive(Debug, Deserialize)]
pub struct Bot {
    pub owner: Option<BotOwner>,
}

#[derive(Debug, Deserialize)]
pub struct BotOwner {
    pub user: Option<UserRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserRef {
    pub id: NotionUserId,
}

impl User {
    /// The person behind the token: itself for a user token, the owner for a personal bot.
    pub fn person(self) -> Option<NotionUserId> {
        if self.kind.as_deref() == Some("person") {
            return Some(self.id);
        }
        self.bot?.owner?.user.map(|u| u.id)
    }
}

#[derive(Debug, Deserialize)]
pub struct Listing {
    pub results: Vec<Page>,
}

#[derive(Debug, Deserialize)]
pub struct Page {
    pub id: NotionPageId,
    pub url: String,
    pub last_edited_time: DateTime<Utc>,
    pub last_edited_by: Option<UserRef>,
    #[serde(default)]
    pub parent: Value,
    #[serde(default)]
    pub properties: Map<String, Value>,
}

impl Page {
    /// The page's title property, whatever it is called.
    pub fn title(&self) -> String {
        self.properties
            .values()
            .find(|p| p["type"] == "title")
            .map(|p| plain_text(&p["title"]))
            .unwrap_or_default()
    }

    fn property(&self, name: &PropertyName) -> &Value {
        self.properties.get(name.as_str()).unwrap_or(&Value::Null)
    }

    /// A status or select property's current option.
    pub fn choice(&self, name: &PropertyName) -> Option<String> {
        let prop = self.property(name);
        prop.pointer("/status/name")
            .or_else(|| prop.pointer("/select/name"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    pub fn has_person(&self, name: &PropertyName, user: &NotionUserId) -> bool {
        self.property(name)["people"]
            .as_array()
            .is_some_and(|people| people.iter().any(|p| p["id"] == user.as_str()))
    }

    /// A date property's `start` and `end` (`end` is null for single dates).
    pub fn date(&self, name: &PropertyName) -> (Option<String>, Option<String>) {
        let date = &self.property(name)["date"];
        let get = |key: &str| date[key].as_str().map(str::to_owned);
        (get("start"), get("end"))
    }

    pub fn parent_data_source(&self) -> Option<DataSourceId> {
        self.parent["data_source_id"]
            .as_str()
            .map(DataSourceId::from)
    }

    pub fn editor(&self) -> Option<&NotionUserId> {
        self.last_edited_by.as_ref().map(|u| &u.id)
    }

    /// Every `{"object":"user","id":..,"name":..}` in the properties (people, created by, ...).
    pub fn named_users(&self) -> Vec<(NotionUserId, String)> {
        let mut found = Vec::new();
        for value in self.properties.values() {
            collect_users(value, &mut found);
        }
        found
    }
}

fn collect_users(value: &Value, found: &mut Vec<(NotionUserId, String)>) {
    match value {
        Value::Object(map) => {
            if map.get("object").and_then(Value::as_str) == Some("user")
                && let (Some(id), Some(name)) = (
                    map.get("id").and_then(Value::as_str),
                    map.get("name").and_then(Value::as_str),
                )
            {
                found.push((NotionUserId::from(id), name.to_owned()));
            }
            map.values().for_each(|v| collect_users(v, found));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_users(v, found)),
        _ => {}
    }
}

/// Concatenated `plain_text` of a rich-text array.
pub fn plain_text(rich: &Value) -> String {
    rich.as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p["plain_text"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
pub struct DataSource {
    #[serde(default)]
    pub title: Value,
}

#[derive(Debug, Deserialize)]
pub struct Markdown {
    pub markdown: String,
}
