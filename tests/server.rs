//! End-to-end tests: a real server on 127.0.0.1:0, spoken to over TCP.

mod common;

use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::thread;

use analytics::app::{Collector, Config};
use analytics::http;
use analytics::report::Report;
use analytics::store::load_events;
use common::{beacon, get, request, send_raw, TempFile};

// 2026-12-26T12:00:00Z, the server's clock in these tests.
const NOON_MS: i64 = 1_798_286_400_000;

fn start(data: &Path, token: Option<&str>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Collector::new(Config {
        data_path: data.to_path_buf(),
        report_token: token.map(str::to_string),
    });
    thread::spawn(move || http::serve(listener, move |req| app.handle(req, NOON_MS)));
    addr
}

#[test]
fn the_fixture_store_reports_as_expected() {
    let data = TempFile::new("fixture");
    std::fs::copy("tests/fixtures/events.tsv", &data.0).unwrap();
    let addr = start(&data.0, None);

    let r = get(addr, "/api/report?from=2026-12-24&to=2026-12-26");
    assert_eq!(r.status, 200);
    assert_eq!(
        r.header("content-type").as_deref(),
        Some("application/json; charset=utf-8")
    );
    let got: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    let want: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("tests/fixtures/report.json").unwrap()).unwrap();
    assert_eq!(got, want);
    // Keys come out in the documented order.
    assert!(r
        .body
        .starts_with(r#"{"from":"2026-12-24","to":"2026-12-26","pageviews":5,"days":["#));

    let page = get(addr, "/report?from=2026-12-24&to=2026-12-26");
    assert_eq!(page.status, 200);
    assert!(page
        .body
        .contains("<span class=total>5</span> pageviews from 2026-12-24 to 2026-12-26 (UTC)"));
    assert!(page
        .body
        .contains("<tr><td>/</td><td class=n>3</td><td class=bar><span style=\"width:100%\"></span></td></tr>"));
    assert!(page
        .body
        .contains("<tr><td>/blog</td><td class=n>1</td><td class=bar><span style=\"width:33%\"></span></td></tr>"));
    assert!(page.body.contains("<td>news.ycombinator.com</td><td class=n>2</td>"));
    assert!(page.body.contains("<td>download</td><td class=n>1</td>"));
}

#[test]
fn beacons_over_the_wire_reach_the_report() {
    let data = TempFile::new("wire");
    let addr = start(&data.0, None);

    let r = beacon(
        addr,
        r#"{"p":"/pricing?utm_campaign=winter&email=a@b.test","r":"https://news.ycombinator.com/item?id=1","t":1798286399000}"#,
    );
    assert_eq!(r.status, 204);
    assert_eq!(r.body, "");
    assert_eq!(r.header("set-cookie"), None);
    assert_eq!(r.header("cache-control").as_deref(), Some("no-store"));
    assert_eq!(beacon(addr, r#"{"n":"signup","p":"/pricing"}"#).status, 204);

    let stored = std::fs::read_to_string(&data.0).unwrap();
    assert_eq!(
        stored,
        "1798286399000\t/pricing\tnews.ycombinator.com\t\t\twinter\t\t\t\n1798286400000\t/pricing\t\t\t\t\t\t\tsignup\n"
    );

    let report: Report = serde_json::from_str(&get(addr, "/api/report").body).unwrap();
    assert_eq!((report.from.as_str(), report.to.as_str()), ("2026-11-27", "2026-12-26"));
    assert_eq!(report.days.len(), 30);
    assert_eq!(report.pageviews, 1);
    assert_eq!(report.top_campaigns[0].campaign, "winter");
    assert_eq!(report.events[0].name, "signup");
}

#[test]
fn bot_beacons_are_answered_but_not_stored() {
    let data = TempFile::new("bots");
    let addr = start(&data.0, None);
    for ua in [
        "User-Agent: curl/8.5.0",
        "User-Agent: Mozilla/5.0 (compatible; Googlebot/2.1)",
    ] {
        assert_eq!(request(addr, "POST", "/e", &[ua], r#"{"p":"/"}"#).status, 204);
    }
    assert!(!data.0.exists());
}

#[test]
fn concurrent_beacons_each_get_one_whole_line() {
    let data = TempFile::new("concurrent");
    let addr = start(&data.0, None);
    let workers: Vec<_> = (0..16)
        .map(|w| {
            thread::spawn(move || {
                for i in 0..10 {
                    assert_eq!(beacon(addr, &format!(r#"{{"p":"/w{w}/{i}"}}"#)).status, 204);
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    let text = std::fs::read_to_string(&data.0).unwrap();
    assert_eq!(text.lines().count(), 160);
    assert_eq!(load_events(&data.0).unwrap().len(), 160);
    let report: Report = serde_json::from_str(&get(addr, "/api/report").body).unwrap();
    assert_eq!(report.pageviews, 160);
}

#[test]
fn the_snippet_and_redirect_are_served() {
    let data = TempFile::new("snippet");
    let addr = start(&data.0, None);
    let js = get(addr, "/a.js");
    assert_eq!(js.status, 200);
    assert_eq!(
        js.header("content-type").as_deref(),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(js.header("content-length"), Some(js.body.len().to_string()));
    assert!(js.body.contains("navigator.sendBeacon"));

    let head = request(addr, "HEAD", "/a.js", &[], "");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-length"), Some(js.body.len().to_string()));
    assert_eq!(head.body, "");

    let home = get(addr, "/");
    assert_eq!(home.status, 302);
    assert_eq!(home.header("location").as_deref(), Some("/report"));
}

#[test]
fn oversized_and_malformed_requests_are_refused() {
    let data = TempFile::new("refused");
    let addr = start(&data.0, None);
    let big = format!(r#"{{"p":"/{}"}}"#, "a".repeat(5000));
    assert_eq!(beacon(addr, &big).status, 413);
    let huge = format!(r#"{{"p":"/{}"}}"#, "a".repeat(100_000));
    assert_eq!(beacon(addr, &huge).status, 413);
    assert_eq!(beacon(addr, "not json").status, 400);
    assert_eq!(send_raw(addr, b"nonsense\r\n\r\n").status, 400);
    assert_eq!(
        send_raw(addr, b"POST /e HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").status,
        411
    );
    assert_eq!(get(addr, "/missing").status, 404);
    let wrong = get(addr, "/e");
    assert_eq!(wrong.status, 405);
    assert_eq!(wrong.header("allow").as_deref(), Some("POST"));
    assert!(!data.0.exists());
}

#[test]
fn the_report_token_is_checked_over_the_wire() {
    let data = TempFile::new("token");
    let addr = start(&data.0, Some("s3cret"));
    let denied = get(addr, "/report");
    assert_eq!(denied.status, 401);
    assert_eq!(denied.body, r#"{"error":"missing or wrong token"}"#);
    assert_eq!(get(addr, "/api/report?token=s3cret").status, 200);
    assert_eq!(
        request(addr, "GET", "/api/report", &["Authorization: Bearer s3cret"], "").status,
        200
    );
    assert_eq!(beacon(addr, r#"{"p":"/"}"#).status, 204);
}
