//! Reading the Notion-flavoured markdown `GET /v1/pages/{id}/markdown` returns.

use std::sync::LazyLock;

use regex::Regex;

use crate::model::{DataSourceId, NotionUserId};

static MENTION_USER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"<mention-user url="user://([^/"]+)(?:/([^"]*))?"(?:\s*/>|>([^<]*)</mention-user>)"#,
    )
    .expect("valid regex")
});
static MENTION_OTHER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"<mention-[a-z-]+[^>]*>([^<]*)</mention-[a-z-]+>").expect("valid regex")
});
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").expect("valid regex"));
static INLINE_DATABASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<database [^>]*data-source-url="collection://([^"]+)"[^>]*>([^<]*)</database>"#)
        .expect("valid regex")
});

/// Longest snippet kept for one mention.
const SNIPPET_CHARS: usize = 160;

/// Users mentioned anywhere on the page, with their display name (or email when unnamed).
pub fn mentioned_users(markdown: &str) -> Vec<(NotionUserId, String)> {
    MENTION_USER
        .captures_iter(markdown)
        .filter_map(|c| {
            let name = c
                .get(3)
                .map(|m| m.as_str().trim())
                .filter(|n| !n.is_empty())
                .or_else(|| c.get(2).map(|m| m.as_str()))?;
            Some((NotionUserId::from(&c[1]), name.to_owned()))
        })
        .collect()
}

/// The lines that mention `user`, as readable text.
pub fn mentions_of(markdown: &str, user: &NotionUserId) -> Vec<String> {
    let needle = format!("user://{user}");
    markdown
        .lines()
        .filter(|line| line.contains(&needle))
        .map(readable)
        .filter(|line| !line.is_empty())
        .collect()
}

/// A markdown line with mentions as `@Name`/text, other tags dropped and list markers trimmed.
fn readable(line: &str) -> String {
    let named = MENTION_USER.replace_all(line, |c: &regex::Captures<'_>| {
        let name = c
            .get(3)
            .map(|m| m.as_str())
            .filter(|n| !n.is_empty())
            .or_else(|| c.get(2).map(|m| m.as_str()))
            .unwrap_or("someone");
        format!("@{name}")
    });
    let linked = MENTION_OTHER.replace_all(&named, "$1");
    let plain = TAG.replace_all(&linked, "");
    let trimmed = plain
        .trim()
        .trim_start_matches(['#', '-', '*', '>'])
        .trim()
        .replace("**", "");
    if trimmed.chars().count() > SNIPPET_CHARS {
        let cut: String = trimmed.chars().take(SNIPPET_CHARS - 1).collect();
        format!("{cut}…")
    } else {
        trimmed
    }
}

/// The data source of the inline database titled `title`, e.g. a week page's `Updates` table.
pub fn inline_data_source(markdown: &str, title: &str) -> Option<DataSourceId> {
    INLINE_DATABASE
        .captures_iter(markdown)
        .find(|c| c[2].trim() == title)
        .map(|c| DataSourceId::from(&c[1]))
}

/// A heading and how many of the bullets under it have something written in them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub filled: usize,
}

/// Headings that hold a bulleted list, in page order. Headings without any bullet (tables, prose)
/// are left out, since they are not something you fill in.
pub fn bullet_sections(markdown: &str) -> Vec<Section> {
    let mut sections: Vec<(String, Option<usize>)> = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix('#') {
            sections.push((heading.trim_start_matches('#').trim().to_owned(), None));
        } else if let Some(content) = bullet(trimmed) {
            let Some((_, filled)) = sections.last_mut() else {
                continue;
            };
            let count = filled.get_or_insert(0);
            if !TAG.replace_all(content, "").trim().is_empty() {
                *count += 1;
            }
        }
    }
    sections
        .into_iter()
        .filter_map(|(heading, filled)| filled.map(|filled| Section { heading, filled }))
        .collect()
}

/// The text of a list item, or `None` for any other line. A lone `-` is an empty item.
fn bullet(line: &str) -> Option<&str> {
    if line == "-" || line == "*" {
        return Some("");
    }
    line.strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| {
            let (number, rest) = line.split_once(". ")?;
            number.chars().all(|c| c.is_ascii_digit()).then_some(rest)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "3ffd872b-594c-8120-b757-00028ee1d9fd";

    fn me() -> NotionUserId {
        NotionUserId::from(ME)
    }

    #[test]
    fn finds_lines_that_mention_you_and_makes_them_readable() {
        let md = format!(
            "# Plan\n- Ask <mention-user url=\"user://{ME}/robert@example.com\">robert</mention-user> about **regions** in <mention-page url=\"https://x\">US Hosting</mention-page>\n- Unrelated <mention-user url=\"user://other/jo@example.com\">Jo</mention-user>\n"
        );
        assert_eq!(
            mentions_of(&md, &me()),
            ["Ask @robert about regions in US Hosting"]
        );
    }

    #[test]
    fn learns_names_and_falls_back_to_email() {
        let md = format!(
            "<mention-user url=\"user://{ME}/robert@example.com\">Robert B</mention-user> and <mention-user url=\"user://u2/jo@example.com\"></mention-user>"
        );
        assert_eq!(
            mentioned_users(&md),
            [
                (me(), "Robert B".to_owned()),
                (NotionUserId::from("u2"), "jo@example.com".to_owned())
            ]
        );
    }

    #[test]
    fn long_snippets_are_cut() {
        let md = format!(
            "{} <mention-user url=\"user://{ME}/r@x\">r</mention-user>",
            "x".repeat(300)
        );
        let snippet = &mentions_of(&md, &me())[0];
        assert_eq!(snippet.chars().count(), SNIPPET_CHARS);
        assert!(snippet.ends_with('…'));
    }

    #[test]
    fn finds_the_inline_database_by_title() {
        let md = "---\nName: Week\n---\n\n<database url=\"https://app.notion.com/p/2496\" inline=\"true\" data-source-url=\"collection://3c66ec2a-205c-826e-bde3-0721d5703fcc\">Updates</database>";
        assert_eq!(
            inline_data_source(md, "Updates"),
            Some(DataSourceId::from("3c66ec2a-205c-826e-bde3-0721d5703fcc"))
        );
        assert_eq!(inline_data_source(md, "Other"), None);
    }

    #[test]
    fn counts_filled_bullets_per_heading() {
        let md = "### This week\n<span color=\"gray\">hint</span>\n<empty-block/>\n- **Shipped** a thing\n- Another\n\t- nested detail\n### Blockers & open questions\n-\n### Next week\n- \n### GitHub\n<table header-row=\"true\">\n</table>";
        assert_eq!(
            bullet_sections(md),
            [
                Section {
                    heading: "This week".into(),
                    filled: 3
                },
                Section {
                    heading: "Blockers & open questions".into(),
                    filled: 0
                },
                Section {
                    heading: "Next week".into(),
                    filled: 0
                },
            ]
        );
    }
}
