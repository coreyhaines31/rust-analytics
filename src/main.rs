//! Reads settings from the environment and starts the server:
//!
//! - `ANALYTICS_PORT`: port to listen on (default 8787)
//! - `ANALYTICS_BIND`: `127.0.0.1` (default) or `0.0.0.0` for every interface
//! - `ANALYTICS_DATA`: event file path (default `analytics-events.tsv`)
//! - `ANALYTICS_REPORT_TOKEN`: when set, the reports require this token

use std::env;
use std::net::TcpListener;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use analytics::app::{Collector, Config};
use analytics::http;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn main() -> ExitCode {
    let port: u16 = match env::var("ANALYTICS_PORT")
        .unwrap_or_else(|_| "8787".into())
        .parse::<u16>()
    {
        Ok(p) if p > 0 => p,
        _ => {
            eprintln!("analytics: ANALYTICS_PORT must be a port number from 1 to 65535");
            return ExitCode::from(2);
        }
    };
    let bind = env::var("ANALYTICS_BIND").unwrap_or_else(|_| "127.0.0.1".into());
    if bind != "127.0.0.1" && bind != "0.0.0.0" {
        eprintln!("analytics: ANALYTICS_BIND must be 127.0.0.1 or 0.0.0.0");
        return ExitCode::from(2);
    }
    let data_path = env::var("ANALYTICS_DATA").unwrap_or_else(|_| "analytics-events.tsv".into());
    let token = env::var("ANALYTICS_REPORT_TOKEN").ok().filter(|t| !t.is_empty());
    let guarded = if token.is_some() { " (token required)" } else { "" };

    let listener = match TcpListener::bind((bind.as_str(), port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("analytics: could not listen on {bind}:{port}: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("analytics: listening on http://{bind}:{port}, storing events in {data_path}");
    eprintln!("analytics: snippet at /a.js, report at /report{guarded}");

    let app = Collector::new(Config {
        data_path: data_path.into(),
        report_token: token,
    });
    match http::serve(listener, move |req| app.handle(req, now_ms())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("analytics: {e}");
            ExitCode::FAILURE
        }
    }
}
