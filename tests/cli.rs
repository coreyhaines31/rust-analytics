//! End-to-end tests of the `analytics` binary: settings, exit codes, and a real run on loopback.

mod common;

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{beacon, get, TempFile};

fn analytics() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_analytics"));
    for var in [
        "ANALYTICS_PORT",
        "ANALYTICS_BIND",
        "ANALYTICS_DATA",
        "ANALYTICS_REPORT_TOKEN",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

fn run(envs: &[(&str, &str)]) -> Output {
    analytics().envs(envs.iter().copied()).output().unwrap()
}

/// A loopback port that was free a moment ago.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Kills the server when the test ends, even when it fails.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn bad_ports_exit_2() {
    for port in ["0", "65536", "http", "-1", ""] {
        let out = run(&[("ANALYTICS_PORT", port)]);
        assert_eq!(out.status.code(), Some(2), "port {port:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "analytics: ANALYTICS_PORT must be a port number from 1 to 65535\n"
        );
    }
}

#[test]
fn bad_bind_addresses_exit_2() {
    let out = run(&[("ANALYTICS_BIND", "localhost")]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "analytics: ANALYTICS_BIND must be 127.0.0.1 or 0.0.0.0\n"
    );
}

#[test]
fn a_port_in_use_exits_1() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let out = run(&[("ANALYTICS_PORT", &port)]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).starts_with(&format!("analytics: could not listen on 127.0.0.1:{port}"))
    );
}

#[test]
fn the_binary_collects_and_reports() {
    let data = TempFile::new("cli");
    let port = free_port();
    let child = analytics()
        .env("ANALYTICS_PORT", port.to_string())
        .env("ANALYTICS_DATA", &data.0)
        .env("ANALYTICS_REPORT_TOKEN", "s3cret")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = Server(child);

    let mut lines = BufReader::new(server.0.stderr.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    assert_eq!(
        first,
        format!(
            "analytics: listening on http://127.0.0.1:{port}, storing events in {}",
            data.0.display()
        )
    );
    assert_eq!(
        lines.next().unwrap().unwrap(),
        "analytics: snippet at /a.js, report at /report (token required)"
    );

    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(addr).is_err() {
        assert!(Instant::now() < deadline, "the server did not start listening");
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(beacon(addr, r#"{"p":"/from-the-binary"}"#).status, 204);
    assert_eq!(get(addr, "/api/report").status, 401);
    let report = get(addr, "/api/report?token=s3cret");
    assert_eq!(report.status, 200);
    assert!(report
        .body
        .contains(r#""top_pages":[{"path":"/from-the-binary","pageviews":1}]"#));
    assert!(std::fs::read_to_string(&data.0)
        .unwrap()
        .contains("\t/from-the-binary\t"));
}
