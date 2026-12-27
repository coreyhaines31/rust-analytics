//! The snippet and the HTTP routes.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::http::{form_get, parse_form, Request, Response};
use crate::report::{build_report, day_of, render_html, resolve_range};
use crate::store::{
    append_event, clean_field, clean_path, load_events, referrer_host, utm_from, Event, LoadError, MAX_EVENT_NAME_BYTES,
};

/// The largest pageview body accepted, in bytes.
pub const MAX_BEACON_BYTES: usize = 4096;

/// How far a browser's clock may be from the server's before the server's time is used, in
/// milliseconds (one day).
pub const MAX_CLOCK_SKEW_MS: i64 = 86_400_000;

/// The script a site includes with `<script defer src="https://stats.example.com/a.js"></script>`.
/// It posts the path and the referrer of each page view to `/e` on the server it was loaded
/// from, including `history.pushState` navigations. It sets no cookies and stores nothing in
/// the browser. Referrers from the same site are sent as "". Of the page's query string, only
/// the UTM parameters are sent. `rustAnalytics.track("signup")` records a custom event.
pub const SNIPPET: &str = r#"(function () {
  var s = document.currentScript;
  if (!s) return;
  var url = new URL(s.src).origin + "/e";
  var keys = ["utm_source", "utm_medium", "utm_campaign", "utm_content", "utm_term"];
  var last = null;
  var first = true;
  function utm() {
    var q = new URLSearchParams(location.search), out = [];
    keys.forEach(function (k) { var v = q.get(k); if (v) out.push(k + "=" + encodeURIComponent(v)); });
    return out.length ? "?" + out.join("&") : "";
  }
  function send() {
    var p = location.pathname;
    if (p === last) return;
    last = p;
    var r = first ? document.referrer : "";
    first = false;
    try { if (r && new URL(r).host === location.host) r = ""; } catch (e) { r = ""; }
    post({ p: p + utm(), r: r, t: Date.now() });
  }
  function post(data) {
    var body = JSON.stringify(data);
    if (navigator.sendBeacon && navigator.sendBeacon(url, body)) return;
    fetch(url, { method: "POST", body: body, keepalive: true, mode: "no-cors" });
  }
  window.rustAnalytics = {
    track: function (name) {
      if (typeof name === "string" && name) post({ n: name, p: location.pathname + utm(), t: Date.now() });
    }
  };
  send();
  var push = history.pushState;
  history.pushState = function () { push.apply(this, arguments); send(); };
  addEventListener("popstate", send);
})();
"#;

/// Where events are stored and, when set, the token the report pages require.
#[derive(Clone, Debug)]
pub struct Config {
    pub data_path: PathBuf,
    pub report_token: Option<String>,
}

/// One pageview or custom event as the snippet sends it: path, referrer URL, the browser's Unix
/// time in ms, and a custom event's name ("" or absent for a pageview).
#[derive(Clone, Debug, Deserialize)]
pub struct Beacon {
    pub p: String,
    #[serde(default)]
    pub r: String,
    #[serde(default)]
    pub t: i64,
    #[serde(default)]
    pub n: String,
}

/// The event to store for `b`, received at server time `now_ms`. The browser's time is kept
/// when it is within [`MAX_CLOCK_SKEW_MS`] of the server's; otherwise the server's time is used.
pub fn event_from(b: &Beacon, now_ms: i64) -> Event {
    let skew = b.t.abs_diff(now_ms);
    let ts = if b.t > 0 && skew <= MAX_CLOCK_SKEW_MS as u64 {
        b.t
    } else {
        now_ms
    };
    Event {
        ts_ms: ts,
        path: clean_path(&b.p),
        referrer: referrer_host(&b.r),
        utm: utm_from(&b.p),
        name: clean_field(b.n.trim(), MAX_EVENT_NAME_BYTES),
    }
}

/// Whether a User-Agent looks like a crawler, bot or scripted HTTP client rather than a
/// browser: it contains, ignoring case, a piece that common crawlers and HTTP tools send.
pub fn looks_like_bot(user_agent: &str) -> bool {
    const MARKERS: [&str; 10] = [
        "bot",
        "spider",
        "crawl",
        "slurp",
        "curl",
        "wget",
        "python-requests",
        "python-urllib",
        "go-http-client",
        "scrapy",
    ];
    let ua = user_agent.to_ascii_lowercase();
    MARKERS.iter().any(|m| ua.contains(m))
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
}

fn error_json(status: u16, message: &str) -> Response {
    Response::json(status, &ErrorBody { error: message }).with_header("cache-control", "no-store")
}

/// Compares two byte strings in time that depends only on their length.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

enum Route {
    Snippet,
    Ingest,
    JsonReport,
    HtmlReport,
    Home,
}

/// The analytics server: serves the snippet, stores pageviews and answers reports.
pub struct Collector {
    cfg: Config,
    /// Serializes appends so lines from concurrent requests never interleave.
    write_lock: Mutex<()>,
}

impl Collector {
    pub fn new(cfg: Config) -> Collector {
        Collector {
            cfg,
            write_lock: Mutex::new(()),
        }
    }

    /// Whether `req` may read reports: always when no token is configured, else when it sends
    /// the token as `Authorization: Bearer <token>` or a `token` query parameter.
    fn authorized(&self, req: &Request, pairs: &[(String, String)]) -> bool {
        let Some(want) = &self.cfg.report_token else {
            return true;
        };
        let got = req.bearer().or_else(|| form_get(pairs, "token")).unwrap_or("");
        ct_eq(got.as_bytes(), want.as_bytes())
    }

    /// The response to `req`, received at Unix time `now_ms`.
    pub fn handle(&self, req: &Request, now_ms: i64) -> Response {
        let (route, allow) = match req.path.as_str() {
            "/a.js" => (Route::Snippet, "GET, HEAD"),
            "/e" => (Route::Ingest, "POST"),
            "/api/report" => (Route::JsonReport, "GET, HEAD"),
            "/report" => (Route::HtmlReport, "GET, HEAD"),
            "/" => (Route::Home, "GET, HEAD"),
            _ => return Response::text(404, "text/plain; charset=utf-8", "not found\n"),
        };
        let method = if req.method == "HEAD" {
            "GET"
        } else {
            req.method.as_str()
        };
        if !allow.split(", ").any(|m| m == method) {
            return Response::text(405, "text/plain; charset=utf-8", "method not allowed\n")
                .with_header("allow", allow);
        }
        match route {
            Route::Snippet => Response::text(200, "text/javascript; charset=utf-8", SNIPPET)
                .with_header("cache-control", "public, max-age=3600"),
            Route::Ingest => self.ingest(req, now_ms),
            Route::Home => Response::status(302).with_header("location", "/report"),
            Route::JsonReport | Route::HtmlReport => {
                let pairs = parse_form(&req.query);
                if !self.authorized(req, &pairs) {
                    return error_json(401, "missing or wrong token");
                }
                let range = match resolve_range(form_get(&pairs, "from"), form_get(&pairs, "to"), day_of(now_ms)) {
                    Ok(r) => r,
                    Err(bad) => return error_json(400, bad.reason),
                };
                let events = match load_events(&self.cfg.data_path) {
                    Ok(events) => events,
                    Err(LoadError::Io(e)) => {
                        return error_json(500, &format!("could not read the event store: {:?}", e.kind()))
                    }
                    Err(LoadError::Malformed) => return error_json(500, "the event store is not UTF-8 text"),
                };
                let report = build_report(&events, range);
                if matches!(route, Route::JsonReport) {
                    Response::json(200, &report).with_header("cache-control", "no-store")
                } else {
                    let token = form_get(&pairs, "token").unwrap_or("");
                    Response::text(200, "text/html; charset=utf-8", render_html(&report, token))
                        .with_header("cache-control", "no-store")
                }
            }
        }
    }

    fn ingest(&self, req: &Request, now_ms: i64) -> Response {
        if req.body.len() > MAX_BEACON_BYTES {
            return Response::status(413);
        }
        // Bots get the same answer as browsers, but nothing is stored, the user agent included.
        if looks_like_bot(req.header("user-agent").unwrap_or("")) {
            return Response::no_content().with_header("cache-control", "no-store");
        }
        let Ok(beacon) = serde_json::from_slice::<Beacon>(&req.body) else {
            return error_json(400, "expected JSON like {\"p\":\"/pricing\",\"r\":\"\"}");
        };
        let event = event_from(&beacon, now_ms);
        let stored = {
            let _guard = self.write_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            append_event(&self.cfg.data_path, &event)
        };
        if let Err(e) = stored {
            return error_json(500, &format!("could not store the event: {:?}", e.kind()));
        }
        Response::no_content().with_header("cache-control", "no-store")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{DayCount, EventCount, PageCount, Report};
    use crate::store::Utm;
    use std::path::Path;

    // 2026-12-26T12:00:00Z in Unix milliseconds.
    const NOON_MS: i64 = 1_798_286_400_000;

    /// A collector on a fresh, empty store file, removed when it is dropped.
    struct Fixture {
        app: Collector,
        path: PathBuf,
    }

    impl Fixture {
        fn new(token: Option<&str>) -> Fixture {
            use std::sync::atomic::{AtomicU32, Ordering};
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("analytics-app-{}-{n}.tsv", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let cfg = Config {
                data_path: path.clone(),
                report_token: token.map(str::to_string),
            };
            Fixture {
                app: Collector::new(cfg),
                path,
            }
        }

        fn call(&self, req: Request) -> Response {
            self.app.handle(&req, NOON_MS)
        }

        fn post(&self, headers: &[(&str, &str)], body: &str) -> Response {
            let mut req = Request::new("POST", "/e").with_body(body);
            for (name, value) in headers {
                req = req.with_header(name, value);
            }
            self.call(req)
        }

        fn get(&self, target: &str) -> Response {
            self.call(Request::new("GET", target))
        }

        fn stored(&self) -> String {
            std::fs::read_to_string(&self.path).unwrap()
        }

        fn store_path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    fn ingest_stores_a_cleaned_pageview() {
        let f = Fixture::new(None);
        let beacon = r#"{"p":"/pricing?utm_source=mail","r":"https://www.News.test/item?id=7","t":1798286399000}"#;
        let r = f.post(&[("Content-Type", "text/plain")], beacon);
        assert_eq!(r.status, 204);
        assert_eq!(r.header("set-cookie"), None);
        // A browser clock days off is replaced by the server's.
        assert_eq!(f.post(&[], r#"{"p":"/","t":5}"#).status, 204);
        assert_eq!(
            f.stored(),
            "1798286399000\t/pricing\tnews.test\tmail\t\t\t\t\t\n1798286400000\t/\t\t\t\t\t\t\t\n"
        );
    }

    #[test]
    fn the_browser_clock_is_kept_only_within_a_day() {
        let b = |t: i64| Beacon {
            p: "/".into(),
            r: String::new(),
            t,
            n: String::new(),
        };
        assert_eq!(
            event_from(&b(NOON_MS + MAX_CLOCK_SKEW_MS), NOON_MS).ts_ms,
            NOON_MS + MAX_CLOCK_SKEW_MS
        );
        assert_eq!(
            event_from(&b(NOON_MS - MAX_CLOCK_SKEW_MS), NOON_MS).ts_ms,
            NOON_MS - MAX_CLOCK_SKEW_MS
        );
        assert_eq!(event_from(&b(NOON_MS + MAX_CLOCK_SKEW_MS + 1), NOON_MS).ts_ms, NOON_MS);
        assert_eq!(event_from(&b(-1), NOON_MS).ts_ms, NOON_MS);
        assert_eq!(event_from(&b(i64::MIN), NOON_MS).ts_ms, NOON_MS);
    }

    #[test]
    fn ingest_keeps_utm_parameters_and_drops_the_rest_of_the_query() {
        let f = Fixture::new(None);
        let beacon = r#"{"p":"/sale?email=ada%40example.com&utm_source=news&utm_medium=email&utm_campaign=winter&utm_content=hero&utm_term=boots&gclid=abc"}"#;
        assert_eq!(f.post(&[], beacon).status, 204);
        let stored = f.stored();
        assert_eq!(stored, "1798286400000\t/sale\t\tnews\temail\twinter\thero\tboots\t\n");
        assert!(!stored.contains("ada") && !stored.contains("abc"));
        let json = f.get("/api/report");
        assert!(json
            .body_text()
            .contains(r#""top_campaigns":[{"campaign":"winter","pageviews":1}]"#));
    }

    #[test]
    fn user_agents_of_crawlers_and_http_tools_look_like_bots() {
        assert!(looks_like_bot(
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
        ));
        assert!(looks_like_bot("Mozilla/5.0 (compatible; YandexSpider/3.0)"));
        assert!(looks_like_bot("CCBot/2.0 (https://commoncrawl.org/faq/)"));
        assert!(looks_like_bot("Mozilla/5.0 (compatible; Yahoo! Slurp)"));
        assert!(looks_like_bot("curl/8.5.0"));
        assert!(looks_like_bot("Wget/1.21.4"));
        assert!(looks_like_bot("python-requests/2.31.0"));
        assert!(looks_like_bot("Go-http-client/1.1"));
        assert!(!looks_like_bot(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Safari/605.1.15"
        ));
        assert!(!looks_like_bot(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:121.0) Gecko/20100101 Firefox/121.0"
        ));
        assert!(!looks_like_bot(""));
    }

    #[test]
    fn ingest_ignores_bots_and_never_stores_the_user_agent() {
        let f = Fixture::new(None);
        let bot = f.post(
            &[("User-Agent", "Mozilla/5.0 (compatible; bingbot/2.0)")],
            r#"{"p":"/bot"}"#,
        );
        assert_eq!(bot.status, 204);
        assert_eq!(
            f.post(&[("User-Agent", "python-requests/2.31.0")], r#"{"p":"/script"}"#)
                .status,
            204
        );
        assert!(!f.store_path().exists());
        let browser = "Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0";
        assert_eq!(f.post(&[("User-Agent", browser)], r#"{"p":"/human"}"#).status, 204);
        assert_eq!(f.stored(), "1798286400000\t/human\t\t\t\t\t\t\t\n");
    }

    #[test]
    fn custom_events_are_stored_by_name_and_counted_apart_from_pageviews() {
        let f = Fixture::new(None);
        assert_eq!(f.post(&[], r#"{"p":"/pricing"}"#).status, 204);
        assert_eq!(f.post(&[], r#"{"n":" signup ","p":"/pricing"}"#).status, 204);
        assert_eq!(f.post(&[], r#"{"n":"signup","p":"/"}"#).status, 204);
        assert_eq!(f.post(&[], r#"{"n":"download\tpdf","p":"/docs"}"#).status, 204);
        assert!(f.stored().contains("1798286400000\t/pricing\t\t\t\t\t\t\tsignup\n"));
        let report: Report = serde_json::from_str(f.get("/api/report").body_text()).unwrap();
        assert_eq!(report.pageviews, 1);
        assert_eq!(
            report.top_pages,
            vec![PageCount {
                path: "/pricing".into(),
                pageviews: 1
            }]
        );
        assert_eq!(
            report.events,
            vec![
                EventCount {
                    name: "signup".into(),
                    count: 2
                },
                EventCount {
                    name: "downloadpdf".into(),
                    count: 1
                },
            ]
        );
        assert!(f
            .get("/report")
            .body_text()
            .contains("<td>signup</td><td class=n>2</td>"));
    }

    #[test]
    fn event_names_are_cut_to_64_bytes() {
        let f = Fixture::new(None);
        let body = format!(r#"{{"n":"{}","p":"/"}}"#, "x".repeat(100));
        assert_eq!(f.post(&[], &body).status, 204);
        assert!(f
            .stored()
            .ends_with(&format!("\t{}\n", "x".repeat(MAX_EVENT_NAME_BYTES))));
    }

    #[test]
    fn ingest_refuses_bodies_that_are_not_pageviews() {
        let f = Fixture::new(None);
        assert_eq!(f.post(&[], "not json").status, 400);
        assert_eq!(f.post(&[], r#"{"r":"https://x.test/"}"#).status, 400);
        let err = f.post(&[], "[]");
        assert_eq!(err.status, 400);
        assert!(err.body_text().starts_with(r#"{"error":"expected JSON like"#));
        assert_eq!(
            f.post(&[], &format!(r#"{{"p":"/{}"}}"#, "a".repeat(MAX_BEACON_BYTES)))
                .status,
            413
        );
        assert_eq!(f.get("/e").status, 405);
        assert_eq!(f.get("/e").header("allow"), Some("POST"));
        assert!(!f.store_path().exists());
    }

    #[test]
    fn unknown_paths_and_methods_are_refused() {
        let f = Fixture::new(None);
        assert_eq!(f.get("/nope").status, 404);
        assert_eq!(f.call(Request::new("POST", "/api/report")).status, 405);
        assert_eq!(
            f.call(Request::new("DELETE", "/report")).header("allow"),
            Some("GET, HEAD")
        );
        assert_eq!(f.call(Request::new("HEAD", "/a.js")).status, 200);
        let home = f.get("/");
        assert_eq!((home.status, home.header("location")), (302, Some("/report")));
    }

    #[test]
    fn the_json_report_covers_the_requested_days() {
        let f = Fixture::new(None);
        let day = 86_400_000;
        // Older history goes straight into the store; ingest would re-stamp it with today.
        append_event(
            f.store_path(),
            &Event {
                ts_ms: NOON_MS - 2 * day,
                path: "/old".into(),
                ..Event::default()
            },
        )
        .unwrap();
        append_event(
            f.store_path(),
            &Event {
                ts_ms: NOON_MS - day,
                path: "/".into(),
                ..Event::default()
            },
        )
        .unwrap();
        assert_eq!(f.post(&[], r#"{"p":"/"}"#).status, 204);
        assert_eq!(f.post(&[], r#"{"p":"/blog"}"#).status, 204);
        let r = f.get("/api/report?from=2026-12-25&to=2026-12-26");
        assert_eq!(r.status, 200);
        assert_eq!(r.header("content-type"), Some("application/json; charset=utf-8"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        let report: Report = serde_json::from_str(r.body_text()).unwrap();
        assert_eq!(report.pageviews, 3);
        assert_eq!(
            report.days,
            vec![
                DayCount {
                    date: "2026-12-25".into(),
                    pageviews: 1
                },
                DayCount {
                    date: "2026-12-26".into(),
                    pageviews: 2
                },
            ]
        );
        assert_eq!(
            report.top_pages,
            vec![
                PageCount {
                    path: "/".into(),
                    pageviews: 2
                },
                PageCount {
                    path: "/blog".into(),
                    pageviews: 1
                }
            ]
        );
        let backwards = f.get("/api/report?from=2026-12-27&to=2026-12-26");
        assert_eq!(backwards.status, 400);
        assert_eq!(backwards.body_text(), r#"{"error":"from must not be after to"}"#);
        assert_eq!(f.get("/api/report?from=yesterday").status, 400);
    }

    #[test]
    fn a_store_that_is_not_text_is_an_error() {
        let f = Fixture::new(None);
        std::fs::write(f.store_path(), [0xff, 0xfe, b'\n']).unwrap();
        let r = f.get("/api/report");
        assert_eq!(r.status, 500);
        assert_eq!(r.body_text(), r#"{"error":"the event store is not UTF-8 text"}"#);
    }

    #[test]
    fn the_html_report_and_snippet_are_served() {
        let f = Fixture::new(None);
        assert_eq!(f.post(&[], r#"{"p":"/hello"}"#).status, 204);
        let page = f.get("/report");
        assert_eq!(page.status, 200);
        assert!(page.header("content-type").unwrap().starts_with("text/html"));
        assert!(page.body_text().contains("<td>/hello</td><td class=n>1</td>"));
        let js = f.get("/a.js");
        assert_eq!(js.status, 200);
        assert!(js.header("content-type").unwrap().starts_with("text/javascript"));
        assert_eq!(js.header("cache-control"), Some("public, max-age=3600"));
        assert!(js.body_text().contains("sendBeacon"));
        assert!(js.body_text().contains("window.rustAnalytics"));
        assert!(!js.body_text().contains("cookie"));
        assert!(!js.body_text().contains("localStorage"));
    }

    #[test]
    fn a_configured_token_guards_the_reports() {
        let f = Fixture::new(Some("s3cret"));
        assert_eq!(f.get("/api/report").status, 401);
        assert_eq!(f.get("/api/report?token=nope").status, 401);
        assert_eq!(f.get("/api/report?token=s3cre").status, 401);
        assert_eq!(f.get("/api/report?token=s3cret").status, 200);
        assert_eq!(
            f.call(Request::new("GET", "/report").with_header("Authorization", "Bearer s3cret"))
                .status,
            200
        );
        assert_eq!(
            f.call(Request::new("GET", "/report").with_header("Authorization", "Bearer wrong"))
                .status,
            401
        );
        // The date form keeps the token so the next range still loads.
        let page = f.get("/report?token=s3cret");
        assert!(page
            .body_text()
            .contains("<input type=hidden name=token value=\"s3cret\">"));
        // Ingest stays open so any page can report a view.
        assert_eq!(f.post(&[], r#"{"p":"/"}"#).status, 204);
        // The snippet stays open too.
        assert_eq!(f.get("/a.js").status, 200);
    }

    #[test]
    fn utm_values_survive_the_store() {
        let f = Fixture::new(None);
        assert_eq!(f.post(&[], r#"{"p":"/?utm_campaign=a%09b&utm_source=x"}"#).status, 204);
        let events = load_events(f.store_path()).unwrap();
        assert_eq!(
            events[0].utm,
            Utm {
                source: "x".into(),
                campaign: "ab".into(),
                ..Utm::default()
            }
        );
    }
}
