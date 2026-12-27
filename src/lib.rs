//! rust-analytics: a tiny self-hosted pageview collector.
//!
//! One small binary serves a JavaScript snippet, stores pageviews and named custom events in a
//! local tab-separated file, and reports pageviews, top pages, top referrers, top UTM campaigns
//! and event counts for any date range, as JSON or a plain HTML page.
//!
//! - [`store`] cleans, encodes, appends and loads events.
//! - [`report`] resolves date ranges, counts events and renders the HTML page.
//! - [`app`] holds the snippet and the HTTP routes.
//! - [`http`] is the small HTTP/1.1 server the routes run on.

pub mod app;
pub mod http;
pub mod report;
pub mod store;
