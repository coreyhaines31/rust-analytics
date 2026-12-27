//! Date ranges, counting, and the HTML report page.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::http::encode_component;
use crate::store::Event;

/// Milliseconds in one UTC day.
pub const DAY_MS: i64 = 86_400_000;

/// The most days one report may cover.
pub const MAX_RANGE_DAYS: i64 = 366;

/// How many top pages, referrers, campaigns and event names a report lists.
pub const TOP_N: usize = 10;

/// An inclusive range of UTC days, as day numbers from 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub first_day: i64,
    pub last_day: i64,
}

/// Why a requested date range was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadRange {
    pub reason: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayCount {
    pub date: String,
    pub pageviews: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageCount {
    pub path: String,
    pub pageviews: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferrerCount {
    pub referrer: String,
    pub pageviews: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignCount {
    pub campaign: String,
    pub pageviews: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventCount {
    pub name: String,
    pub count: u64,
}

/// Pageviews in a date range: the total, one count per day (including empty days), and the
/// most viewed pages, referring hosts and `utm_campaign` values, most views first. Custom
/// events are counted apart, by name, most frequent first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub from: String,
    pub to: String,
    pub pageviews: u64,
    pub days: Vec<DayCount>,
    pub top_pages: Vec<PageCount>,
    pub top_referrers: Vec<ReferrerCount>,
    pub top_campaigns: Vec<CampaignCount>,
    pub events: Vec<EventCount>,
}

/// The UTC day number of a Unix millisecond timestamp.
pub fn day_of(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(DAY_MS)
}

/// The day number of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The year, month and day of a day number (Howard Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `YYYY-MM-DD` for a UTC day number.
pub fn format_day(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The UTC day number of a `YYYY-MM-DD` date.
pub fn parse_day(s: &str) -> Result<i64, BadRange> {
    let bad = BadRange {
        reason: "dates must look like 2026-12-26",
    };
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| {
        b[r].iter()
            .try_fold(0i64, |n, &c| c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0')))
    };
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return Err(bad);
    }
    let (Some(y), Some(m), Some(d)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return Err(bad);
    };
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return Err(bad);
    }
    Ok(days_from_civil(y, m, d))
}

/// The range a report covers. A missing `to` is `today`; a missing `from` is 29 days before
/// `to`, so the default is the last 30 days. Fails when `from` is after `to` or the range is
/// longer than [`MAX_RANGE_DAYS`].
pub fn resolve_range(from: Option<&str>, to: Option<&str>, today: i64) -> Result<Range, BadRange> {
    let last = match to {
        Some(t) => parse_day(t)?,
        None => today,
    };
    let first = match from {
        Some(f) => parse_day(f)?,
        None => last - 29,
    };
    if first > last {
        return Err(BadRange {
            reason: "from must not be after to",
        });
    }
    if last - first + 1 > MAX_RANGE_DAYS {
        return Err(BadRange {
            reason: "a report covers at most 366 days",
        });
    }
    Ok(Range {
        first_day: first,
        last_day: last,
    })
}

/// The [`TOP_N`] keys with the most views, most first; ties sort by key so reports are stable.
fn top(counts: HashMap<&str, u64>) -> Vec<(String, u64)> {
    let mut all: Vec<(&str, u64)> = counts.into_iter().collect();
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    all.into_iter().take(TOP_N).map(|(k, n)| (k.to_string(), n)).collect()
}

/// Counts the events that fall inside `range`.
pub fn build_report(events: &[Event], range: Range) -> Report {
    let span = (range.last_day - range.first_day + 1) as usize;
    let mut per_day = vec![0u64; span];
    let mut total = 0u64;
    let mut pages: HashMap<&str, u64> = HashMap::new();
    let mut referrers: HashMap<&str, u64> = HashMap::new();
    let mut campaigns: HashMap<&str, u64> = HashMap::new();
    let mut names: HashMap<&str, u64> = HashMap::new();
    for e in events {
        let day = day_of(e.ts_ms);
        if day < range.first_day || day > range.last_day {
            continue;
        }
        if !e.name.is_empty() {
            *names.entry(&e.name).or_default() += 1;
            continue;
        }
        per_day[(day - range.first_day) as usize] += 1;
        total += 1;
        *pages.entry(&e.path).or_default() += 1;
        if !e.referrer.is_empty() {
            *referrers.entry(&e.referrer).or_default() += 1;
        }
        if !e.utm.campaign.is_empty() {
            *campaigns.entry(&e.utm.campaign).or_default() += 1;
        }
    }
    Report {
        from: format_day(range.first_day),
        to: format_day(range.last_day),
        pageviews: total,
        days: per_day
            .iter()
            .enumerate()
            .map(|(i, &n)| DayCount {
                date: format_day(range.first_day + i as i64),
                pageviews: n,
            })
            .collect(),
        top_pages: top(pages)
            .into_iter()
            .map(|(path, pageviews)| PageCount { path, pageviews })
            .collect(),
        top_referrers: top(referrers)
            .into_iter()
            .map(|(referrer, pageviews)| ReferrerCount { referrer, pageviews })
            .collect(),
        top_campaigns: top(campaigns)
            .into_iter()
            .map(|(campaign, pageviews)| CampaignCount { campaign, pageviews })
            .collect(),
        events: top(names)
            .into_iter()
            .map(|(name, count)| EventCount { name, count })
            .collect(),
    }
}

/// `s` with `&`, `<`, `>`, `"` and `'` escaped for HTML text and attribute values.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// One table row with a proportional bar; `max` is the largest count in the table.
fn bar_row(label: &str, n: u64, max: u64) -> String {
    let pct = if max == 0 { 0 } else { n * 100 / max };
    format!(
        "<tr><td>{}</td><td class=n>{n}</td><td class=bar><span style=\"width:{pct}%\"></span></td></tr>\n",
        escape_html(label)
    )
}

/// A titled table of `rows`, or `empty` when there are none.
fn section(out: &mut String, title: &str, empty: &str, rows: &[(&str, u64)]) {
    out.push_str(&format!("<h2>{title}</h2>\n"));
    if rows.is_empty() {
        out.push_str(&format!("<p class=empty>{empty}</p>\n"));
        return;
    }
    out.push_str("<table>\n");
    let max = rows[0].1;
    for (label, n) in rows {
        out.push_str(&bar_row(label, *n, max));
    }
    out.push_str("</table>\n");
}

/// The report as a self-contained HTML page with a date picker form. It loads no scripts,
/// fonts or images. A non-empty `token` is carried into the form and the JSON link.
pub fn render_html(r: &Report, token: &str) -> String {
    let token_query = if token.is_empty() {
        String::new()
    } else {
        format!("&token={}", encode_component(token))
    };
    let mut out = String::new();
    out.push_str("<!doctype html>\n<html lang=en><head><meta charset=utf-8>");
    out.push_str("<meta name=viewport content=\"width=device-width,initial-scale=1\">");
    out.push_str(&format!("<title>Pageviews {} to {}</title><style>", r.from, r.to));
    out.push_str(
        "body{font:15px/1.5 system-ui,sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem;color:#1d1d1f}",
    );
    out.push_str("h1{font-size:1.4rem}h2{font-size:1.05rem;margin-top:2rem}table{width:100%;border-collapse:collapse}");
    out.push_str(
        "td{padding:.25rem .5rem;border-bottom:1px solid #eee;vertical-align:middle}td.n{text-align:right;width:5rem}",
    );
    out.push_str("td.bar{width:40%}td.bar span{display:block;height:.6rem;background:#c0392b;border-radius:2px}");
    out.push_str(".total{font-size:2rem;font-weight:600}form{display:flex;gap:.5rem;align-items:end;flex-wrap:wrap}");
    out.push_str("label{display:flex;flex-direction:column;font-size:.85rem}.empty{color:#888}");
    out.push_str("</style></head><body>\n<h1>Pageviews</h1>\n");
    out.push_str(&format!(
        "<form method=get action=\"\"><label>From<input type=date name=from value=\"{}\"></label>",
        escape_html(&r.from)
    ));
    out.push_str(&format!(
        "<label>To<input type=date name=to value=\"{}\"></label>",
        escape_html(&r.to)
    ));
    if !token.is_empty() {
        out.push_str(&format!(
            "<input type=hidden name=token value=\"{}\">",
            escape_html(token)
        ));
    }
    out.push_str("<button>Show</button>");
    out.push_str(&format!(
        " <a href=\"api/report?from={}&amp;to={}{}\">JSON</a></form>\n",
        r.from,
        r.to,
        escape_html(&token_query)
    ));
    out.push_str(&format!(
        "<p><span class=total>{}</span> pageviews from {} to {} (UTC)</p>\n",
        r.pageviews, r.from, r.to
    ));

    let pages: Vec<(&str, u64)> = r.top_pages.iter().map(|p| (p.path.as_str(), p.pageviews)).collect();
    section(&mut out, "Top pages", "No pageviews in this range.", &pages);
    let refs: Vec<(&str, u64)> = r
        .top_referrers
        .iter()
        .map(|x| (x.referrer.as_str(), x.pageviews))
        .collect();
    section(&mut out, "Top referrers", "No referrers in this range.", &refs);
    let campaigns: Vec<(&str, u64)> = r
        .top_campaigns
        .iter()
        .map(|x| (x.campaign.as_str(), x.pageviews))
        .collect();
    section(&mut out, "Top campaigns", "No UTM campaigns in this range.", &campaigns);
    let names: Vec<(&str, u64)> = r.events.iter().map(|x| (x.name.as_str(), x.count)).collect();
    section(&mut out, "Events", "No custom events in this range.", &names);

    out.push_str("<h2>By day</h2>\n<table>\n");
    let max_day = r.days.iter().map(|d| d.pageviews).max().unwrap_or(0);
    for d in &r.days {
        out.push_str(&bar_row(&d.date, d.pageviews, max_day));
    }
    out.push_str("</table>\n</body></html>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Utm;

    // 2026-12-24 is day 20811 since 1970-01-01.
    const DEC_24: i64 = 20_811;

    fn at(day: i64, hour: i64, path: &str, referrer: &str) -> Event {
        Event {
            ts_ms: day * DAY_MS + hour * 3_600_000,
            path: path.into(),
            referrer: referrer.into(),
            ..Event::default()
        }
    }

    fn from_campaign(day: i64, path: &str, campaign: &str) -> Event {
        Event {
            ts_ms: day * DAY_MS,
            path: path.into(),
            utm: Utm {
                source: "news".into(),
                campaign: campaign.into(),
                ..Utm::default()
            },
            ..Event::default()
        }
    }

    #[test]
    fn days_convert_both_ways() {
        assert_eq!(parse_day("2026-12-24"), Ok(DEC_24));
        assert_eq!(format_day(DEC_24), "2026-12-24");
        assert_eq!(day_of(DEC_24 * DAY_MS + DAY_MS - 1), DEC_24);
        assert_eq!(day_of(-1), -1);
        assert_eq!(format_day(0), "1970-01-01");
        assert_eq!(parse_day("2024-02-29").map(format_day), Ok("2024-02-29".to_string()));
        assert_eq!(parse_day("2000-03-01").map(format_day), Ok("2000-03-01".to_string()));
    }

    #[test]
    fn impossible_dates_are_refused() {
        for s in [
            "2026-02-29",
            "2026-13-01",
            "2026-00-10",
            "2026-04-31",
            "2026-1-01",
            "+026-01-01",
            "2026-12-26x",
        ] {
            assert!(parse_day(s).is_err(), "{s}");
        }
    }

    #[test]
    fn the_default_range_is_the_last_30_days() {
        let r = resolve_range(None, None, DEC_24).unwrap();
        assert_eq!(
            r,
            Range {
                first_day: DEC_24 - 29,
                last_day: DEC_24
            }
        );
        let only_to = resolve_range(None, Some("2026-12-10"), DEC_24).unwrap();
        assert_eq!(only_to.last_day - only_to.first_day, 29);
    }

    #[test]
    fn bad_ranges_are_refused() {
        assert!(resolve_range(Some("2026-12-25"), Some("2026-12-24"), DEC_24).is_err());
        assert!(resolve_range(Some("12/24/2026"), None, DEC_24).is_err());
        assert!(resolve_range(Some("2024-01-01"), Some("2026-01-01"), DEC_24).is_err());
        // 366 days is the most a range may cover.
        assert!(resolve_range(Some("2025-12-24"), Some("2026-12-24"), DEC_24).is_ok());
        assert!(resolve_range(Some("2025-12-23"), Some("2026-12-24"), DEC_24).is_err());
    }

    #[test]
    fn the_report_counts_only_events_inside_the_range() {
        let events = vec![
            at(DEC_24 - 1, 23, "/too-early", ""),
            at(DEC_24, 0, "/", "news.test"),
            at(DEC_24, 9, "/pricing", ""),
            at(DEC_24, 10, "/", "news.test"),
            at(DEC_24 + 1, 8, "/blog", "search.test"),
            at(DEC_24 + 1, 9, "/", ""),
            at(DEC_24 + 2, 0, "/too-late", "news.test"),
        ];
        let r = build_report(
            &events,
            Range {
                first_day: DEC_24,
                last_day: DEC_24 + 1,
            },
        );
        assert_eq!((r.from.as_str(), r.to.as_str()), ("2026-12-24", "2026-12-25"));
        assert_eq!(r.pageviews, 5);
        assert_eq!(
            r.days,
            vec![
                DayCount {
                    date: "2026-12-24".into(),
                    pageviews: 3
                },
                DayCount {
                    date: "2026-12-25".into(),
                    pageviews: 2
                },
            ]
        );
        // Most views first; the tie between /blog and /pricing sorts by path.
        assert_eq!(
            r.top_pages,
            vec![
                PageCount {
                    path: "/".into(),
                    pageviews: 3
                },
                PageCount {
                    path: "/blog".into(),
                    pageviews: 1
                },
                PageCount {
                    path: "/pricing".into(),
                    pageviews: 1
                },
            ]
        );
        assert_eq!(
            r.top_referrers,
            vec![
                ReferrerCount {
                    referrer: "news.test".into(),
                    pageviews: 2
                },
                ReferrerCount {
                    referrer: "search.test".into(),
                    pageviews: 1
                },
            ]
        );
    }

    #[test]
    fn top_lists_keep_ten_entries() {
        let mut events: Vec<Event> = (0..12).map(|i| at(DEC_24, 1, &format!("/p{i:02}"), "")).collect();
        events.push(at(DEC_24, 2, "/p11", ""));
        let r = build_report(
            &events,
            Range {
                first_day: DEC_24,
                last_day: DEC_24,
            },
        );
        assert_eq!(r.top_pages.len(), TOP_N);
        assert_eq!(
            r.top_pages[0],
            PageCount {
                path: "/p11".into(),
                pageviews: 2
            }
        );
        assert_eq!(r.top_pages[9].path, "/p08");
    }

    #[test]
    fn the_report_ranks_utm_campaigns_by_pageviews() {
        let events = vec![
            from_campaign(DEC_24, "/", "spring"),
            from_campaign(DEC_24, "/sale", "winter"),
            from_campaign(DEC_24, "/", "winter"),
            from_campaign(DEC_24 - 1, "/", "spring"),
            from_campaign(DEC_24 - 1, "/", "spring"),
            at(DEC_24, 2, "/", ""),
            // A custom event from a campaign is not a campaign pageview.
            Event {
                ts_ms: DEC_24 * DAY_MS,
                path: "/".into(),
                utm: Utm {
                    campaign: "spring".into(),
                    ..Utm::default()
                },
                name: "signup".into(),
                ..Event::default()
            },
        ];
        let r = build_report(
            &events,
            Range {
                first_day: DEC_24,
                last_day: DEC_24,
            },
        );
        assert_eq!(r.pageviews, 4);
        assert_eq!(
            r.top_campaigns,
            vec![
                CampaignCount {
                    campaign: "winter".into(),
                    pageviews: 2
                },
                CampaignCount {
                    campaign: "spring".into(),
                    pageviews: 1
                },
            ]
        );
        let page = render_html(&r, "");
        assert!(page.contains("<h2>Top campaigns</h2>\n<table>\n<tr><td>winter</td><td class=n>2</td>"));
    }

    #[test]
    fn the_html_report_escapes_stored_text() {
        let events = vec![at(DEC_24, 1, "/<script>alert(1)</script>", "")];
        let page = render_html(
            &build_report(
                &events,
                Range {
                    first_day: DEC_24,
                    last_day: DEC_24,
                },
            ),
            "",
        );
        assert!(page.contains("/&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!page.contains("<script>"));
    }

    #[test]
    fn an_empty_report_says_so_and_carries_the_token() {
        let r = build_report(
            &[],
            Range {
                first_day: DEC_24,
                last_day: DEC_24,
            },
        );
        let page = render_html(&r, "a&b");
        assert!(page.contains("<p class=empty>No pageviews in this range.</p>"));
        assert!(page.contains("<p class=empty>No custom events in this range.</p>"));
        assert!(page.contains("<input type=hidden name=token value=\"a&amp;b\">"));
        assert!(page.contains("href=\"api/report?from=2026-12-24&amp;to=2026-12-24&amp;token=a%26b\""));
        assert!(page.contains("<tr><td>2026-12-24</td><td class=n>0</td><td class=bar><span style=\"width:0%\">"));
    }
}
