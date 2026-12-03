//! Notion via `ntn api`: rows assigned to you, pages that mention you, this week's recurring pages
//! and recent edits to the data sources you follow.
//!
//! Notion's public API has no inbox, so mentions come from scanning recently edited pages. Their
//! markdown is cached until the page's `last_edited_time` moves, so a quiet workspace costs one
//! search per poll.

mod api;
mod markdown;

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::{Source, SourceError};
use crate::config::{NotionAssigned, NotionConfig, NotionFeed, NotionWeekly, NotionWeeklyRow};
use crate::exec::{CliRunner, CommandSpec};
use crate::model::{
    DataSourceId, Fingerprint, Item, ItemId, ItemKind, NotionPageId, NotionUserId, SourceId,
};
use api::{Listing, Markdown, Page};
use markdown::Section;

pub const ASSIGNED: &str = "notion.assigned";
pub const MENTION: &str = "notion.mention";
pub const WEEKLY: &str = "notion.weekly";
pub const ACTIVITY: &str = "notion.activity";

/// Mentions found on one version of a page.
struct Scanned {
    edited: DateTime<Utc>,
    snippets: Vec<String>,
}

pub struct NotionSource {
    config: NotionConfig,
    clock: fn() -> DateTime<Utc>,
    me: Mutex<Option<NotionUserId>>,
    /// Notion won't list users to a personal token, so names are learned from pages as they pass.
    names: Mutex<HashMap<NotionUserId, String>>,
    data_sources: Mutex<HashMap<DataSourceId, String>>,
    scanned: Mutex<HashMap<NotionPageId, Scanned>>,
}

/// Items in priority order, one per page: a page assigned to you is not also listed as activity.
#[derive(Default)]
struct Collected {
    items: Vec<Item>,
    pages: HashSet<NotionPageId>,
}

impl Collected {
    fn push(&mut self, page: &NotionPageId, item: Item) {
        if self.pages.insert(page.clone()) {
            self.items.push(item);
        }
    }
}

/// FNV-1a, so a fingerprint stays the same across runs and Rust releases.
fn stable_hash(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

impl NotionSource {
    pub fn new(config: NotionConfig) -> Self {
        Self {
            config,
            clock: Utc::now,
            me: Mutex::new(None),
            names: Mutex::new(HashMap::new()),
            data_sources: Mutex::new(HashMap::new()),
            scanned: Mutex::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    fn with_clock(mut self, clock: fn() -> DateTime<Utc>) -> Self {
        self.clock = clock;
        self
    }

    async fn json<T: serde::de::DeserializeOwned>(
        cli: &dyn CliRunner,
        spec: &CommandSpec,
    ) -> Result<T, SourceError> {
        Ok(cli.run(spec).await?.json(spec)?)
    }

    async fn me(&self, cli: &dyn CliRunner) -> Result<NotionUserId, SourceError> {
        if let Some(me) = self.me.lock().expect("poisoned").clone() {
            return Ok(me);
        }
        let user: api::User = Self::json(cli, &api::me_spec()).await?;
        let me = user.person().ok_or(SourceError::NoNotionUser)?;
        *self.me.lock().expect("poisoned") = Some(me.clone());
        Ok(me)
    }

    async fn query(cli: &dyn CliRunner, spec: &CommandSpec) -> Result<Vec<Page>, SourceError> {
        let listing: Listing = Self::json(cli, spec).await?;
        Ok(listing.results)
    }

    fn assigned_spec(cfg: &NotionAssigned, me: &NotionUserId) -> CommandSpec {
        let any_of: Vec<Value> = cfg
            .people
            .iter()
            .map(|p| json!({"property": p, "people": {"contains": me}}))
            .collect();
        let body =
            json!({"page_size": 100, "filter": {"or": any_of}, "sorts": api::newest_first()});
        api::query_spec(&cfg.data_source, &body)
    }

    /// The latest row dated today or earlier: this week's call, this week's update page.
    fn current_spec(&self, cfg: &NotionWeekly) -> CommandSpec {
        let today = (self.clock)().date_naive().to_string();
        let body = json!({
            "page_size": 1,
            "filter": {"property": cfg.date_property, "date": {"on_or_before": today}},
            "sorts": [{"property": cfg.date_property, "direction": "descending"}],
        });
        api::query_spec(&cfg.data_source, &body)
    }

    fn row_spec(table: &DataSourceId, row: &NotionWeeklyRow) -> CommandSpec {
        let body = json!({
            "page_size": 1,
            "filter": {"property": row.title_property, "title": {"equals": row.equals}},
        });
        api::query_spec(table, &body)
    }

    fn feed_spec(&self, cfg: &NotionFeed) -> CommandSpec {
        let cutoff = (self.clock)() - chrono::Duration::days(cfg.days.get());
        let body = json!({
            "page_size": 100,
            "filter": {"timestamp": "last_edited_time", "last_edited_time": {"on_or_after": cutoff.to_rfc3339()}},
            "sorts": api::newest_first(),
        });
        api::query_spec(&cfg.data_source, &body)
    }

    /// The data source's title for the row reference. Only a label, so a failure falls back to
    /// the start of its id.
    async fn data_source_title(&self, cli: &dyn CliRunner, id: &DataSourceId) -> String {
        if let Some(title) = self.data_sources.lock().expect("poisoned").get(id) {
            return title.clone();
        }
        let fetched: Option<api::DataSource> =
            Self::json(cli, &api::data_source_spec(id)).await.ok();
        let title = fetched
            .map(|ds| api::plain_text(&ds.title))
            .filter(|t| !t.is_empty());
        match title {
            Some(title) => {
                self.data_sources
                    .lock()
                    .expect("poisoned")
                    .insert(id.clone(), title.clone());
                title
            }
            None => id.as_str().chars().take(8).collect(),
        }
    }

    /// The configured label, or else the data source's title.
    async fn label(
        &self,
        cli: &dyn CliRunner,
        configured: Option<&String>,
        id: &DataSourceId,
    ) -> String {
        match configured {
            Some(label) => {
                // Mentions on rows of this data source get the same short name.
                self.data_sources
                    .lock()
                    .expect("poisoned")
                    .insert(id.clone(), label.clone());
                label.clone()
            }
            None => self.data_source_title(cli, id).await,
        }
    }

    fn learn(&self, users: impl IntoIterator<Item = (NotionUserId, String)>) {
        self.names.lock().expect("poisoned").extend(users);
    }

    fn learn_from(&self, pages: &[Page]) {
        self.learn(pages.iter().flat_map(Page::named_users));
    }

    fn name_of(&self, user: Option<&NotionUserId>) -> String {
        let Some(user) = user else {
            return String::new();
        };
        self.names
            .lock()
            .expect("poisoned")
            .get(user)
            .cloned()
            .unwrap_or_else(|| user.as_str().chars().take(8).collect())
    }

    fn item(&self, kind: &str, page: &Page, fingerprint: Fingerprint, attrs: Value) -> Item {
        Item {
            id: ItemId::new(format!("notion:{}", page.id)),
            source: self.id(),
            kind: ItemKind::new(kind),
            title: page.title(),
            url: page.url.clone(),
            fingerprint,
            updated_at: page.last_edited_time,
            attrs,
        }
    }

    fn editor_attrs(&self, page: &Page, me: &NotionUserId) -> Value {
        json!({
            "page_id": page.id,
            "editor": page.editor(),
            "editor_name": self.name_of(page.editor()),
            "edited_by_me": page.editor() == Some(me),
        })
    }

    async fn assigned(
        &self,
        cli: &dyn CliRunner,
        me: &NotionUserId,
        cfg: &NotionAssigned,
        out: &mut Collected,
    ) -> Result<(), SourceError> {
        let pages = Self::query(cli, &Self::assigned_spec(cfg, me)).await?;
        self.learn_from(&pages);
        let database = self.label(cli, cfg.label.as_ref(), &cfg.data_source).await;
        for page in pages {
            let status = page.choice(&cfg.status_property);
            if status
                .as_ref()
                .is_some_and(|s| cfg.exclude_status.contains(s))
            {
                continue;
            }
            let roles: Vec<&str> = cfg
                .people
                .iter()
                .filter(|p| page.has_person(p, me))
                .map(|p| p.as_str())
                .collect();
            let fingerprint = Fingerprint::new(format!(
                "{}|{}",
                status.as_deref().unwrap_or_default(),
                page.last_edited_time.to_rfc3339()
            ));
            let mut attrs = self.editor_attrs(&page, me);
            attrs["database"] = json!(database);
            attrs["status"] = json!(status);
            attrs["roles"] = json!(roles);
            let item = self.item(ASSIGNED, &page, fingerprint, attrs);
            out.push(&page.id, item);
        }
        Ok(())
    }

    async fn markdown(cli: &dyn CliRunner, page: &NotionPageId) -> Result<String, SourceError> {
        let md: Markdown = Self::json(cli, &api::markdown_spec(page)).await?;
        Ok(md.markdown)
    }

    async fn weekly(
        &self,
        cli: &dyn CliRunner,
        cfg: &NotionWeekly,
        out: &mut Collected,
    ) -> Result<(), SourceError> {
        let current = Self::query(cli, &self.current_spec(cfg)).await?;
        let Some(week) = current.into_iter().next() else {
            return Ok(());
        };
        let (start, end) = week.date(&cfg.date_property);
        let base = json!({
            "name": cfg.name,
            "week": week.title(),
            "date": start,
            "due": end.or(start),
        });
        let (page, mut item) = match &cfg.row {
            None => {
                let mut attrs = base;
                attrs["state"] = json!("page");
                let fingerprint = Fingerprint::new(week.id.as_str());
                (
                    week.id.clone(),
                    self.item(WEEKLY, &week, fingerprint, attrs),
                )
            }
            Some(row) => self.weekly_row(cli, &week, row, base).await?,
        };
        // Stable across weeks, so a new week reads as a change to the same row.
        item.id = ItemId::new(format!("notion:weekly:{}", cfg.name));
        out.push(&page, item);
        Ok(())
    }

    /// Your row in the week page's inline table, and whether you have written anything in it.
    async fn weekly_row(
        &self,
        cli: &dyn CliRunner,
        week: &Page,
        row: &NotionWeeklyRow,
        mut attrs: Value,
    ) -> Result<(NotionPageId, Item), SourceError> {
        let missing = |source: &Self, mut attrs: Value, why: &str| {
            attrs["state"] = json!("missing");
            attrs["missing"] = json!(why);
            let fingerprint = Fingerprint::new(format!("{}|missing", week.id));
            let mut item = source.item(WEEKLY, week, fingerprint, attrs);
            item.title = format!("{} · {}", week.title(), row.equals);
            (week.id.clone(), item)
        };
        let page_md = Self::markdown(cli, &week.id).await?;
        let Some(table) = markdown::inline_data_source(&page_md, &row.inline_database) else {
            let why = format!("no inline database `{}` on the page", row.inline_database);
            return Ok(missing(self, attrs, &why));
        };
        let rows = Self::query(cli, &Self::row_spec(&table, row)).await?;
        let Some(mine) = rows.into_iter().next() else {
            let why = format!("no `{}` row in {}", row.equals, row.inline_database);
            return Ok(missing(self, attrs, &why));
        };
        let sections = markdown::bullet_sections(&Self::markdown(cli, &mine.id).await?);
        let filled: usize = sections.iter().map(|s| s.filled).sum();
        let state = if filled == 0 { "todo" } else { "written" };
        attrs["state"] = json!(state);
        attrs["sections"] = sections
            .iter()
            .map(|Section { heading, filled }| json!({"heading": heading, "filled": filled}))
            .collect();
        let fingerprint = Fingerprint::new(format!("{}|{state}", mine.id));
        let mut item = self.item(WEEKLY, &mine, fingerprint, attrs);
        item.title = format!("{} · {}", week.title(), row.equals);
        Ok((mine.id.clone(), item))
    }

    /// Mentions on one page, rescanning only when it was edited since the last look. A page
    /// that can't be read keeps what was found before rather than failing the whole poll.
    async fn mentions_on(
        &self,
        cli: &dyn CliRunner,
        page: &Page,
        me: &NotionUserId,
    ) -> Vec<String> {
        if let Some(seen) = self.scanned.lock().expect("poisoned").get(&page.id)
            && seen.edited == page.last_edited_time
        {
            return seen.snippets.clone();
        }
        match Self::markdown(cli, &page.id).await {
            Ok(md) => {
                self.learn(markdown::mentioned_users(&md));
                let snippets = markdown::mentions_of(&md, me);
                self.scanned.lock().expect("poisoned").insert(
                    page.id.clone(),
                    Scanned {
                        edited: page.last_edited_time,
                        snippets: snippets.clone(),
                    },
                );
                snippets
            }
            Err(_) => self
                .scanned
                .lock()
                .expect("poisoned")
                .get(&page.id)
                .map(|s| s.snippets.clone())
                .unwrap_or_default(),
        }
    }

    async fn mentions(
        &self,
        cli: &dyn CliRunner,
        me: &NotionUserId,
        out: &mut Collected,
    ) -> Result<(), SourceError> {
        let cutoff = (self.clock)() - chrono::Duration::days(self.config.mention_scan_days.get());
        let listing: Listing = Self::json(cli, &api::recent_pages_spec()).await?;
        let recent: Vec<Page> = listing
            .results
            .into_iter()
            .filter(|p| p.last_edited_time >= cutoff)
            .collect();
        self.learn_from(&recent);
        let keep: HashSet<&NotionPageId> = recent.iter().map(|p| &p.id).collect();
        self.scanned
            .lock()
            .expect("poisoned")
            .retain(|id, _| keep.contains(id));
        for page in &recent {
            let snippets = self.mentions_on(cli, page, me).await;
            if snippets.is_empty() {
                continue;
            }
            let database = match page.parent_data_source() {
                Some(ds) => self.data_source_title(cli, &ds).await,
                None => "page".to_owned(),
            };
            let mut attrs = self.editor_attrs(page, me);
            attrs["database"] = json!(database);
            attrs["snippets"] = json!(snippets);
            let fingerprint = Fingerprint::new(stable_hash(&snippets.join("\n")));
            let item = self.item(MENTION, page, fingerprint, attrs);
            out.push(&page.id, item);
        }
        Ok(())
    }

    async fn feed(
        &self,
        cli: &dyn CliRunner,
        me: &NotionUserId,
        cfg: &NotionFeed,
        out: &mut Collected,
    ) -> Result<(), SourceError> {
        let pages = Self::query(cli, &self.feed_spec(cfg)).await?;
        self.learn_from(&pages);
        let database = self.label(cli, cfg.label.as_ref(), &cfg.data_source).await;
        for page in pages.iter().filter(|p| p.editor() != Some(me)) {
            let mut attrs = self.editor_attrs(page, me);
            attrs["database"] = json!(database);
            let fingerprint = Fingerprint::new(page.last_edited_time.to_rfc3339());
            let item = self.item(ACTIVITY, page, fingerprint, attrs);
            out.push(&page.id, item);
        }
        Ok(())
    }
}

#[async_trait]
impl Source for NotionSource {
    fn id(&self) -> SourceId {
        SourceId::new("notion")
    }

    fn poll_every(&self) -> Duration {
        self.config.poll_seconds.duration()
    }

    async fn fetch(&self, cli: &dyn CliRunner) -> Result<Vec<Item>, SourceError> {
        let me = self.me(cli).await?;
        let mut out = Collected::default();
        for weekly in &self.config.weekly {
            self.weekly(cli, weekly, &mut out).await?;
        }
        for assigned in &self.config.assigned {
            self.assigned(cli, &me, assigned, &mut out).await?;
        }
        if self.config.mentions {
            self.mentions(cli, &me, &mut out).await?;
        }
        for feed in &self.config.feed {
            self.feed(cli, &me, feed, &mut out).await?;
        }
        Ok(out.items)
    }
}

#[cfg(test)]
mod tests;
