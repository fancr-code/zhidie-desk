use super::{dispatch, is_audit_receipt, Client, ResultType, Routes, HOST};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    thread::{self, JoinHandle},
    time::Duration,
};

const HEALTH: &str = "/zhidie/health";
const GRANT: &str = "/zhidie/connect/grant";
const HEARTBEAT: &str = "/zhidie/heartbeat";
const ERROR: &str = r#"{"ok":false,"error":"busy"}"#;
const TRUNCATED: u16 = 1;

#[test]
fn zhidie_audit_accepts_only_the_expected_receipt() {
    let receipt = r#"{"code":0,"message":"success","data":""}"#;
    let file = format!("https://{HOST}/api/audit/file");
    let accepted = |url: &str| is_audit_receipt(url, 200, receipt);
    assert!(accepted(&file));
    assert!(accepted(&format!("https://{HOST}/api/audit/conn")));
    assert!(!accepted("https://example.org/api/audit/file"));
    assert!(!accepted(&format!("{file}/other")));
    assert!(!is_audit_receipt(&file, 201, receipt));
    for body in [
        ERROR,
        "<html>maintenance</html>",
        r#"{"code":0,"message":"success","data":"","error":"busy"}"#,
    ] {
        assert!(!is_audit_receipt(&file, 200, body));
    }
}

struct Site(SocketAddr, JoinHandle<Vec<String>>);

impl Site {
    fn requests(self) -> Vec<String> {
        // An empty connection stops the listener even if no request was expected.
        drop(TcpStream::connect(self.0).unwrap());
        self.1.join().unwrap()
    }
}

fn site(health: u16, business: u16) -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let mut paths = Vec::new();
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            reader
                .get_ref()
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut lines = reader.by_ref().lines().map(Result::unwrap);
            let Some(first) = lines.next() else { break };
            let path = first.split_whitespace().nth(1).unwrap();
            let headers: Vec<_> = lines.take_while(|s| !s.is_empty()).collect();
            assert!(headers
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&format!("host: {HOST}"))));
            paths.push(path.to_owned());
            let status = if path == HEALTH {
                assert!(first.starts_with("GET "));
                health
            } else {
                assert!(first.starts_with("POST "));
                let mut body = [0; 2];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(&body, b"{}");
                business
            };
            let (mime, body) = match status {
                0 => continue, // Disconnect after receiving the complete request.
                TRUNCATED => {
                    reader
                        .get_mut()
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{")
                        .unwrap();
                    continue;
                }
                200 => ("application/json", r#"{"ok":true}"#),
                502 => ("text/plain", ""),
                _ => ("application/json", ERROR),
            };
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\n\
                Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        paths
    });
    Site(addr, server)
}

fn post(routes: Option<&Routes>, original: SocketAddr, path: &str) -> ResultType<(u16, String)> {
    let client = Client::builder()
        .no_proxy()
        .resolve(HOST, original)
        .build()?;
    let request = client
        .post(format!("http://{HOST}{path}"))
        .timeout(Duration::from_secs(4))
        .body("{}")
        .build()?;
    dispatch(
        routes,
        client,
        request,
        |_| Ok(()),
        |r| Ok((r.status().as_u16(), r.text()?)),
    )
}

#[test]
fn zhidie_refused_connection_uses_backup() {
    let a = site(200, 200);
    let b = site(200, 200);
    let original = a.0;
    let routes = Routes::new([original, b.0]).unwrap();
    assert_eq!(post(Some(&routes), original, GRANT).unwrap().0, 200);
    assert_eq!(a.requests(), [HEALTH, GRANT]);
    assert_eq!(post(Some(&routes), original, GRANT).unwrap().0, 200);
    assert_eq!(b.requests(), [HEALTH, GRANT]);
}

#[test]
fn zhidie_bad_gateway_on_health_skips_grant() {
    let a = site(502, 200);
    let b = site(200, 200);
    let routes = Routes::new([a.0, b.0]).unwrap();
    assert_eq!(post(Some(&routes), a.0, GRANT).unwrap().0, 200);
    assert_eq!(a.requests(), [HEALTH]);
    assert_eq!(b.requests(), [HEALTH, GRANT]);
}

#[test]
fn zhidie_platform_with_a_broken_lan_policy_still_takes_logins() {
    let a = site(503, 200);
    let b = site(503, 200);
    let routes = Routes::new([a.0, b.0]).unwrap();
    assert_eq!(post(Some(&routes), a.0, GRANT).unwrap().0, 200);
    assert_eq!(a.requests(), [HEALTH, GRANT]);
    assert!(b.requests().is_empty());
}

#[test]
fn zhidie_original_path_is_used_when_no_site_answers_the_probe() {
    let (a, b, original) = (site(502, 200), site(502, 200), site(502, 200));
    let routes = Routes::new([a.0, b.0]).unwrap();
    for _ in 0..2 {
        assert_eq!(post(Some(&routes), original.0, GRANT).unwrap().0, 200);
    }
    assert_eq!(original.requests(), [GRANT, GRANT]);
    assert_eq!(a.requests(), [HEALTH]);
    assert_eq!(b.requests(), [HEALTH]);
}

#[test]
fn zhidie_uncertain_grant_is_not_replayed() {
    for status in [0, TRUNCATED, 502] {
        let a = site(200, status);
        let b = site(200, 200);
        let routes = Routes::new([a.0, b.0]).unwrap();
        let response = post(Some(&routes), a.0, GRANT);
        if status != 502 {
            assert!(response.is_err());
        } else {
            assert_eq!(response.unwrap().0, 502);
        }
        assert_eq!(a.requests(), [HEALTH, GRANT]);
        assert!(b.requests().is_empty());
    }
}

#[test]
fn zhidie_business_errors_preserve_status_and_body() {
    for status in [403, 429, 503] {
        let a = site(200, status);
        let b = site(200, 200);
        let routes = Routes::new([a.0, b.0]).unwrap();
        let response = post(Some(&routes), a.0, HEARTBEAT).unwrap();
        assert_eq!(response, (status, ERROR.to_owned()));
        assert_eq!(a.requests(), [HEALTH, HEARTBEAT]);
        assert!(b.requests().is_empty());
    }
}

#[test]
fn zhidie_missing_sites_use_original_client() {
    let a = site(502, 200);
    assert_eq!(post(None, a.0, GRANT).unwrap().0, 200);
    assert_eq!(a.requests(), [GRANT]);
}

#[test]
fn zhidie_disconnected_heartbeat_retries_and_stays_on_backup() {
    for status in [0, TRUNCATED, 502] {
        let a = site(200, status);
        let b = site(200, 200);
        let routes = Routes::new([a.0, b.0]).unwrap();
        for _ in 0..2 {
            assert_eq!(post(Some(&routes), a.0, HEARTBEAT).unwrap().0, 200);
        }
        assert_eq!(a.requests(), [HEALTH, HEARTBEAT]);
        assert_eq!(b.requests(), [HEALTH, HEARTBEAT, HEARTBEAT]);
    }
}
