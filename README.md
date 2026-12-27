# rust-analytics

A tiny self-hosted pageview collector, written in Rust. One small binary serves a JavaScript snippet, stores pageviews and named custom events in a local file, and shows a report of pageviews, top pages, top referrers, top UTM campaigns and event counts for any date range, as JSON or a plain HTML page.

This is the Rust version of [blood-analytics](https://github.com/coreyhaines31/blood-analytics). There is also a Go version, [`go-analytics`](https://github.com/coreyhaines31/go-analytics). This port keeps blood-analytics' routes, settings, store format and report.

It is an open-source marketing primitive: no accounts, no hosted service, no database, no third-party scripts.

## What it collects, and what it doesn't

Each pageview stores the time, the page's path, the host of the referring site, and the page URL's UTM parameters (`utm_source`, `utm_medium`, `utm_campaign`, `utm_content` and `utm_term`). A custom event also stores its name.

- **No cookies.** The server never sends `Set-Cookie`, and the snippet uses no cookies, `localStorage` or `sessionStorage`.
- **No query strings beyond UTM parameters.** `/pricing?email=ada@example.com&utm_source=news` is stored as `/pricing` with `utm_source` `news`. The snippet sends only the UTM parameters, and the server drops any other parameter it receives.
- **No full referrer URLs.** `https://news.ycombinator.com/item?id=1` is stored as `news.ycombinator.com`. Links within your own site count as direct visits.
- **No IP addresses or user agents.** The server reads the `User-Agent` header only to drop bots, and never stores it. Nothing identifies a visitor, so there are no unique-visitor counts.
- **Nothing leaves your server.** The binary makes no outbound requests.

## Build

You need Rust 1.85 or newer ([rustup](https://rustup.rs) installs it).

```sh
git clone https://github.com/coreyhaines31/rust-analytics && cd rust-analytics
cargo test
cargo build --release
# The binary is target/release/analytics
```

### Dependencies

The HTTP server, date handling, URL decoding and storage use only the Rust standard library. Two crates handle JSON, and `Cargo.lock` pins them and what they pull in:

- [`serde`](https://crates.io/crates/serde) with `derive`, to describe the beacon and report types
- [`serde_json`](https://crates.io/crates/serde_json), to read beacons and write reports

There are no dev-dependencies. The tests use local fixtures and a server on `127.0.0.1:0`, never the public internet.

## Run

```sh
./target/release/analytics
# analytics: listening on http://127.0.0.1:8787, storing events in analytics-events.tsv
# analytics: snippet at /a.js, report at /report
```

Settings come from environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `ANALYTICS_PORT` | `8787` | Port to listen on |
| `ANALYTICS_BIND` | `127.0.0.1` | `127.0.0.1` for this machine only, `0.0.0.0` for every interface |
| `ANALYTICS_DATA` | `analytics-events.tsv` | The event file. It is created on the first pageview |
| `ANALYTICS_REPORT_TOKEN` | unset | When set, the reports require this token |

For example, to listen on every interface on port 9000 with a report token:

```sh
ANALYTICS_BIND=0.0.0.0 ANALYTICS_PORT=9000 \
ANALYTICS_DATA=/var/lib/analytics/events.tsv \
ANALYTICS_REPORT_TOKEN=change-me \
./target/release/analytics
```

The binary exits with status `2` when `ANALYTICS_PORT` or `ANALYTICS_BIND` is invalid, and `1` when it cannot listen (for example, the port is taken). It stops on Ctrl-C or `SIGTERM`; each event is written with a single append, so there is nothing to flush. It speaks plain HTTP, so put it behind a reverse proxy such as Caddy or nginx for HTTPS, for example at `https://stats.example.com`.

## Add it to a site

```html
<script defer src="https://stats.example.com/a.js"></script>
```

The snippet sends one pageview when the page loads and one for each `history.pushState` or back/forward navigation, so single-page apps work too. It posts to `/e` on the server it was loaded from, using `navigator.sendBeacon`.

To record a custom event, such as a signup or a download, call `rustAnalytics.track` with its name:

```html
<button onclick="rustAnalytics.track('signup')">Sign up</button>
```

A server can record one without the snippet:

```sh
curl -A my-backend -X POST https://stats.example.com/e -d '{"n": "signup", "p": "/pricing"}'
```

Event names are kept up to 64 bytes. Events count separately from pageviews. (Pass a User-Agent such as `-A my-backend`: the default `curl/…` agent is treated as a bot and dropped.)

## Read the report

- **HTML:** open `https://stats.example.com/report`. Pick a range with the date fields.
- **JSON:** `GET /api/report?from=2026-12-01&to=2026-12-26`

```sh
curl 'http://127.0.0.1:8787/api/report?from=2026-12-25&to=2026-12-26'
curl -H 'Authorization: Bearer change-me' http://127.0.0.1:8787/api/report
```

`from` and `to` are inclusive UTC dates. Without them the report covers the last 30 days. A range can span up to 366 days. A bad date or range answers `400` with `{"error": "..."}`.

```json
{
  "from": "2026-12-25",
  "to": "2026-12-26",
  "pageviews": 3,
  "days": [
    { "date": "2026-12-25", "pageviews": 1 },
    { "date": "2026-12-26", "pageviews": 2 }
  ],
  "top_pages": [
    { "path": "/", "pageviews": 2 },
    { "path": "/blog", "pageviews": 1 }
  ],
  "top_referrers": [
    { "referrer": "news.ycombinator.com", "pageviews": 1 }
  ],
  "top_campaigns": [
    { "campaign": "winter-sale", "pageviews": 1 }
  ],
  "events": [
    { "name": "signup", "count": 2 }
  ]
}
```

Top pages, referrers and campaigns list up to 10 entries each, counting pageviews only, most first, with ties sorted by name. `top_campaigns` groups pageviews by `utm_campaign`. `events` lists up to 10 custom event names, most frequent first.

If `ANALYTICS_REPORT_TOKEN` is set, send the token as `Authorization: Bearer <token>` or add `?token=<token>` to the report URL. A missing or wrong token answers `401`. Ingest stays open so any page can report a view. Without a token, anyone who can reach the server can read the reports.

## Endpoints

| Method and path | What it does |
|---|---|
| `GET /a.js` | The snippet |
| `POST /e` | Stores one pageview, or a custom event when `n` is set. Body: `{"p": "/path?utm_source=x", "r": "referrer URL", "t": unix_ms, "n": "signup"}`; `r`, `t` and `n` are optional. Answers `204`, `400` for a body that is not such JSON, and `413` for a body over 4096 bytes |
| `GET /api/report` | The report as JSON |
| `GET /report` | The report as an HTML page |
| `GET /` | Redirects to `/report` |

`GET` routes also answer `HEAD`. Other paths answer `404`, and a known path with the wrong method answers `405` with an `Allow` header.

The server keeps the browser's timestamp when it is within a day of its own clock, and uses its own time otherwise.

`POST /e` also answers `204`, but stores nothing, when the `User-Agent` contains `bot`, `spider`, `crawl`, `slurp`, `curl`, `wget`, `python-requests`, `python-urllib`, `go-http-client` or `scrapy`, ignoring case.

## Storage

Events go to one append-only, tab-separated file, one line per pageview or custom event. The fields are the time, path, referrer host, `utm_source`, `utm_medium`, `utm_campaign`, `utm_content`, `utm_term` and event name (empty for a pageview):

```text
1798310186007	/pricing	news.ycombinator.com	news	email	winter-sale			
1798310190112	/pricing							signup
```

The format is the same as blood-analytics', so either version can read the other's file. Lines with only the first three fields, written by early versions, still load. Back it up by copying the file. Delete lines to delete data. Lines that don't parse are skipped.

## Limits of v1

- Each report reads the whole event file, which is fine for small and medium sites (a million pageviews is roughly 50 MB).
- Days are UTC.
- Bot filtering matches a short list of User-Agent markers. Bots that pretend to be browsers still count, though most bots don't run JavaScript.
- One process writes the file; don't run two servers on the same file.
- The built-in HTTP server is deliberately small: one request per connection, no keep-alive, no chunked request bodies, no TLS. Run it behind a reverse proxy.
- The snippet's global is `rustAnalytics`, where blood-analytics uses `bloodAnalytics`. Update `track` calls when switching a site between them.

## Code

| File | Contents |
|---|---|
| `src/main.rs` | Reads settings and starts the server |
| `src/app.rs` | The snippet and the HTTP routes |
| `src/http.rs` | The small HTTP/1.1 server, and query string decoding |
| `src/store.rs` | Cleaning, encoding and appending events |
| `src/report.rs` | Date ranges, counting, and the HTML page |
| `tests/server.rs` | End-to-end tests against a server on `127.0.0.1:0` |
| `tests/cli.rs` | End-to-end tests of the binary: settings, exit codes and a real run |
| `tests/fixtures/` | A sample event file and the report it should produce |

Unit tests sit next to the code they test. Run everything with `cargo test`.

## Related

This is a small self-hosted collector. For hosted web analytics and revenue attribution, see [Headstream](https://headstream.app). If you want a tag manager that keeps tracking scripts outside your codebase and checks that they fire, see [TracerKit](https://tracerkit.com). [Magister](https://magistermarketing.com/) is a marketing agent platform that gives AI agents marketing context and tools.

## Other Rust primitives

Other small open-source tools in the same set of Rust primitives:

- [rust-seo-crawler](https://github.com/coreyhaines31/rust-seo-crawler): crawls a site and reports SEO problems
- [rust-forms](https://github.com/coreyhaines31/rust-forms): a single-binary endpoint that stores HTML form submissions
- [rust-links](https://github.com/coreyhaines31/rust-links): a short-link and UTM redirector with click reports
- [rust-email-verifier](https://github.com/coreyhaines31/rust-email-verifier): checks whether an email address can receive mail
- [rust-sitemap](https://github.com/coreyhaines31/rust-sitemap): checks sitemaps and robots.txt, and generates sitemaps
- [rust-structured-data](https://github.com/coreyhaines31/rust-structured-data): checks a page's JSON-LD structured data
- [rust-og-image](https://github.com/coreyhaines31/rust-og-image): writes 1200x630 Open Graph PNG images
- [rust-link-preview](https://github.com/coreyhaines31/rust-link-preview): reads a page's title, description, and Open Graph and Twitter tags
- [rust-uptime](https://github.com/coreyhaines31/rust-uptime): checks a site's status, response time, and TLS certificate expiry
- [rust-webhooks](https://github.com/coreyhaines31/rust-webhooks): stores incoming webhooks and forwards them with retries
- [rust-invoice](https://github.com/coreyhaines31/rust-invoice): renders an invoice PDF from JSON
- [rust-email-auth](https://github.com/coreyhaines31/rust-email-auth): checks a domain's SPF, DMARC, and DKIM records
- [rust-llms-txt](https://github.com/coreyhaines31/rust-llms-txt): checks that a site's llms.txt exists and has the usual shape

## License

[MIT](LICENSE)
