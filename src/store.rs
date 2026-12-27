//! Cleaning, encoding, appending and loading events.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

use crate::http::{form_get, parse_form};

/// The longest path kept, in bytes. Longer paths are cut at a character boundary.
pub const MAX_PATH_BYTES: usize = 512;

/// The longest referrer host kept, in bytes.
pub const MAX_REFERRER_BYTES: usize = 253;

/// The longest UTM value kept, in bytes.
pub const MAX_UTM_BYTES: usize = 200;

/// The longest custom event name kept, in bytes.
pub const MAX_EVENT_NAME_BYTES: usize = 64;

/// The fewest and most tab-separated fields a store line has. Lines written before a field was
/// added have fewer; the missing trailing fields read as "".
const MIN_FIELDS: usize = 3;
const MAX_FIELDS: usize = 9;

/// The campaign parameters of a page's URL; "" when a parameter is absent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Utm {
    pub source: String,
    pub medium: String,
    pub campaign: String,
    pub content: String,
    pub term: String,
}

/// One stored event: when it happened (Unix milliseconds, UTC), the page's path, the host of
/// the page that linked to it ("" for direct visits), the page URL's UTM parameters, and the
/// name of a custom event such as "signup" ("" for a pageview).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    pub ts_ms: i64,
    pub path: String,
    pub referrer: String,
    pub utm: Utm,
    pub name: String,
}

/// Why the event store could not be read.
#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    /// The file is not UTF-8 text.
    Malformed,
}

/// Drops control characters (which include the tab and newline the store uses as separators)
/// and cuts `s` to at most `max` bytes without splitting a character.
pub fn clean_field(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if (c as u32) < 32 || c as u32 == 127 {
            continue;
        }
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

/// The path to store for a reported page: the part before any `?` or `#`, or `/` when the
/// result would not start with `/`. Query strings are dropped so they never store personal data.
pub fn clean_path(raw: &str) -> String {
    let cut = raw.find(['?', '#']).unwrap_or(raw.len());
    let path = clean_field(&raw[..cut], MAX_PATH_BYTES);
    if path.starts_with('/') {
        path
    } else {
        "/".to_string()
    }
}

/// The `utm_source`, `utm_medium`, `utm_campaign`, `utm_content` and `utm_term` values in the
/// query string of `raw`, such as `/pricing?utm_source=news&ref=x`. Other parameters are ignored.
pub fn utm_from(raw: &str) -> Utm {
    let h = raw.find('#').unwrap_or(raw.len());
    let q = raw.find('?').unwrap_or(raw.len());
    if q >= h {
        return Utm::default();
    }
    let pairs = parse_form(&raw[q + 1..h]);
    let value = |key: &str| clean_field(form_get(&pairs, key).unwrap_or("").trim(), MAX_UTM_BYTES);
    Utm {
        source: value("utm_source"),
        medium: value("utm_medium"),
        campaign: value("utm_campaign"),
        content: value("utm_content"),
        term: value("utm_term"),
    }
}

/// The host of a referrer URL such as `https://news.example.com/item?id=1`, lowercased and
/// without `www.`, port, user info, path or query. Anything that is not an `http(s)` URL gives "".
pub fn referrer_host(raw: &str) -> String {
    let s = raw.trim();
    let Some(rest) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) else {
        return String::new();
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host_port = match authority.find('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    let host = &host_port[..host_port.find(':').unwrap_or(host_port.len())];
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return String::new();
    }
    let lower = host.to_ascii_lowercase();
    let bare = lower.strip_prefix("www.").unwrap_or(&lower);
    if bare.len() > MAX_REFERRER_BYTES {
        String::new()
    } else {
        bare.to_string()
    }
}

/// The store's line for `e`:
/// `ts_ms<TAB>path<TAB>referrer<TAB>utm_source<TAB>utm_medium<TAB>utm_campaign<TAB>utm_content<TAB>utm_term<TAB>name<LF>`.
pub fn encode_line(e: &Event) -> String {
    let u = &e.utm;
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        e.ts_ms, e.path, e.referrer, u.source, u.medium, u.campaign, u.content, u.term, e.name
    )
}

/// The events in a store file's text, in file order. Lines that do not parse (for example a
/// line cut short by a crash) are skipped.
pub fn parse_events(text: &str) -> Vec<Event> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < MIN_FIELDS || parts.len() > MAX_FIELDS {
            continue;
        }
        let Some(ts) = parse_timestamp(parts[0]) else {
            continue;
        };
        if !parts[1].starts_with('/') {
            continue;
        }
        let field = |i: usize| parts.get(i).copied().unwrap_or("").to_string();
        out.push(Event {
            ts_ms: ts,
            path: field(1),
            referrer: field(2),
            utm: Utm {
                source: field(3),
                medium: field(4),
                campaign: field(5),
                content: field(6),
                term: field(7),
            },
            name: field(8),
        });
    }
    out
}

/// A non-negative decimal timestamp made only of digits.
fn parse_timestamp(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Appends `e` to the store file at `path` in one write, creating the file when it is missing.
pub fn append_event(path: &Path, e: &Event) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(encode_line(e).as_bytes())
}

/// Every event in the store file at `path`; a missing file holds none. Fails with
/// [`LoadError::Malformed`] when the file is not UTF-8 text.
pub fn load_events(path: &Path) -> Result<Vec<Event>, LoadError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(LoadError::Io(e)),
    };
    let text = String::from_utf8(bytes).map_err(|_| LoadError::Malformed)?;
    Ok(parse_events(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referrer_keeps_only_the_host() {
        assert_eq!(
            referrer_host("https://WWW.News.Example.com:443/item?id=1"),
            "news.example.com"
        );
        assert_eq!(referrer_host("http://user@blog.test/a"), "blog.test");
        assert_eq!(referrer_host("android-app://com.x"), "");
        assert_eq!(referrer_host("https://[::1]:8080/"), "");
        assert_eq!(referrer_host(""), "");
        let long = format!("https://{}.test/", "a".repeat(260));
        assert_eq!(referrer_host(&long), "");
    }

    #[test]
    fn paths_drop_queries_and_fragments() {
        assert_eq!(clean_path("/pricing?utm_source=x#top"), "/pricing");
        assert_eq!(clean_path("/docs#a?b"), "/docs");
        assert_eq!(clean_path("pricing"), "/");
        assert_eq!(clean_path("/a\tb\nc"), "/abc");
    }

    #[test]
    fn long_fields_are_cut_at_a_character_boundary() {
        // "é" is two bytes, so 3 bytes of "éé" keep only the first.
        assert_eq!(clean_field("éé", 3), "é");
        let long = format!("/{}", "x".repeat(600));
        assert_eq!(clean_path(&long).len(), MAX_PATH_BYTES);
    }

    #[test]
    fn utm_values_come_from_the_query_and_nothing_else_does() {
        let u = utm_from(
            "/p?ref=x&utm_source=News+Letter&utm_medium=email&utm_campaign=%E2%9C%93%20winter&utm_term=a%09b#utm_content=no",
        );
        assert_eq!(
            u,
            Utm {
                source: "News Letter".into(),
                medium: "email".into(),
                campaign: "✓ winter".into(),
                content: "".into(),
                term: "ab".into(),
            }
        );
        assert_eq!(utm_from("/p#x?utm_source=hash"), Utm::default());
        assert_eq!(utm_from("/p?email=ada@example.com"), Utm::default());
    }

    #[test]
    fn store_lines_round_trip_and_skip_junk() {
        let a = Event {
            ts_ms: 1_766_793_600_000,
            path: "/".into(),
            ..Event::default()
        };
        let b = Event {
            ts_ms: 1_766_880_000_000,
            path: "/blog/hello".into(),
            referrer: "news.test".into(),
            utm: Utm {
                source: "news".into(),
                campaign: "winter".into(),
                term: "boots".into(),
                ..Utm::default()
            },
            name: String::new(),
        };
        let c = Event {
            ts_ms: 1_766_880_000_001,
            path: "/pricing".into(),
            name: "signup".into(),
            ..Event::default()
        };
        let text = format!(
            "{}garbage\n12\t/x\n{}-5\t/y\t\n1\t/\t\t\t\t\t\t\t\t\textra\n{}",
            encode_line(&a),
            encode_line(&b),
            encode_line(&c)
        );
        assert_eq!(parse_events(&text), vec![a, b, c]);
    }

    #[test]
    fn lines_written_before_utm_columns_still_load() {
        let old = "1766793600000\t/pricing\tnews.test\n";
        assert_eq!(
            parse_events(old),
            vec![Event {
                ts_ms: 1_766_793_600_000,
                path: "/pricing".into(),
                referrer: "news.test".into(),
                ..Event::default()
            }]
        );
    }

    #[test]
    fn a_missing_store_holds_no_events() {
        let path = std::env::temp_dir().join(format!("analytics-missing-{}.tsv", std::process::id()));
        assert!(load_events(&path).unwrap().is_empty());
    }
}
