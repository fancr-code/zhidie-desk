//! Update downloads that survive slow and flaky links: each attempt is capped in time, then the
//! next one resumes with an HTTP Range request from the bytes already in the file. Callers still
//! check size and SHA-256 over the whole file afterwards.
use hbb_common::{anyhow::anyhow, bail, ResultType};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    time::{Duration, Instant},
};

/// One attempt never runs longer than this: a stalled transfer is cut off and resumed.
const ATTEMPT_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Consecutive attempts that add no bytes before giving up.
const MAX_IDLE_ATTEMPTS: u32 = 5;
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
const RESUME_PAUSE: Duration = Duration::from_secs(2);
const RETRY_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Progress for the UI: bytes in the file, and whether the last attempt failed and a retry follows.
pub type Progress<'a> = dyn FnMut(u64, bool) + 'a;
type ResumeValidator = (reqwest::header::HeaderName, reqwest::header::HeaderValue);

enum Failure {
    /// Worth another attempt (network error, cut-off, 5xx, short body).
    Retry(hbb_common::anyhow::Error),
    /// Not going to change on retry (4xx other than 408/429, oversized body).
    Fatal(hbb_common::anyhow::Error),
}

/// Downloads `url` (`size` bytes) into the empty `file` by `deadline`.
pub fn download(
    client: &reqwest::blocking::Client,
    url: &str,
    size: u64,
    file: &mut File,
    deadline: Instant,
    progress: &mut Progress<'_>,
) -> ResultType<()> {
    let mut have = 0_u64;
    let mut idle = 0_u32;
    let mut validator = None;
    loop {
        let before = have;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("下载超时");
        }
        let error = match attempt(client, url, size, file, &mut have, &mut validator, left.min(ATTEMPT_WINDOW), progress) {
            Ok(()) if have == size => return Ok(()),
            Ok(()) => anyhow!("下载中断（{have}/{size}）"),
            Err(Failure::Fatal(error)) => return Err(error),
            Err(Failure::Retry(error)) => error,
        };
        idle = if have > before { 0 } else { idle + 1 };
        if idle >= MAX_IDLE_ATTEMPTS {
            return Err(error);
        }
        progress(have, true);
        // Even after progress, pause briefly so a link that drops every second does not hammer
        // the server.
        let wait = if idle == 0 { RESUME_PAUSE } else { BACKOFF[(idle as usize - 1).min(BACKOFF.len() - 1)] };
        if Instant::now() + wait >= deadline {
            return Err(error);
        }
        hbb_common::throttled_log!(RETRY_LOG_INTERVAL, warn, "zhidie download: retrying at {have}/{size} after {error}");
        std::thread::sleep(wait);
    }
}

fn attempt(
    client: &reqwest::blocking::Client,
    url: &str,
    size: u64,
    file: &mut File,
    have: &mut u64,
    validator: &mut Option<ResumeValidator>,
    timeout: Duration,
    progress: &mut Progress<'_>,
) -> Result<(), Failure> {
    let retry = |error: hbb_common::anyhow::Error| Failure::Retry(error);
    // Byte offsets only mean something on the identity encoding.
    let mut request = client
        .get(url)
        .timeout(timeout)
        .header(reqwest::header::ACCEPT_ENCODING, "identity");
    if *have > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={}-", *have));
        if let Some((_, value)) = validator.as_ref() {
            request = request.header(reqwest::header::IF_RANGE, value);
        }
    }
    let mut response = request.send().map_err(|error| retry(error.into()))?;
    let status = response.status();
    match status.as_u16() {
        206 if *have > 0 => {
            if validator.as_ref().map_or(false, |(header, saved)|
                response.headers().get(header).map_or(false, |value| value != saved)) {
                restart(file, have).map_err(retry)?;
                return Err(retry(anyhow!("续传文件已变更")));
            }
            let range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            if !content_range_matches(range, *have, size) {
                restart(file, have).map_err(retry)?;
                return Err(retry(anyhow!("续传范围不符")));
            }
        }
        200 => {
            // The server ignored the range (or this is the first attempt): start over.
            if *have > 0 {
                restart(file, have).map_err(retry)?;
            }
            if response.content_length().map_or(false, |length| length != size) {
                return Err(Failure::Fatal(anyhow!("安装包大小不符")));
            }
            *validator = response.headers().get(reqwest::header::ETAG)
                .filter(|value| !value.as_bytes().starts_with(b"W/"))
                .map(|value| (reqwest::header::ETAG, value.clone()))
                .or_else(|| response.headers().get(reqwest::header::LAST_MODIFIED)
                    .map(|value| (reqwest::header::LAST_MODIFIED, value.clone())));
        }
        416 => {
            restart(file, have).map_err(retry)?;
            return Err(retry(anyhow!("续传位置无效")));
        }
        408 | 429 | 500..=599 => return Err(retry(anyhow!("下载服务器返回 HTTP {status}"))),
        _ => return Err(Failure::Fatal(anyhow!("下载服务器返回 HTTP {status}"))),
    }
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        let count = response.read(&mut chunk).map_err(|error| retry(error.into()))?;
        if count == 0 {
            break;
        }
        if *have + count as u64 > size {
            return Err(Failure::Fatal(anyhow!("安装包超过清单大小")));
        }
        file.write_all(&chunk[..count]).map_err(|error| Failure::Fatal(error.into()))?;
        *have += count as u64;
        progress(*have, false);
    }
    file.flush().map_err(|error| Failure::Fatal(error.into()))?;
    Ok(())
}

fn restart(file: &mut File, have: &mut u64) -> ResultType<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    *have = 0;
    Ok(())
}

/// `bytes <have>-<size-1>/<size>`: the rest of the same file.
fn content_range_matches(value: &str, have: u64, size: u64) -> bool {
    value.trim() == format!("bytes {}-{}/{}", have, size.saturating_sub(1), size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };

    #[test]
    fn content_range_must_continue_the_same_file() {
        assert!(content_range_matches("bytes 10-99/100", 10, 100));
        assert!(!content_range_matches("bytes 0-99/100", 10, 100));
        assert!(!content_range_matches("bytes 10-99/101", 10, 100));
        assert!(!content_range_matches("", 10, 100));
    }

    /// First response is cut off halfway; the retry must ask for the rest and append it.
    #[test]
    fn zhidie_download_resumes_a_cut_off_transfer_with_range() {
        cut_off_transfer(false);
    }

    #[test]
    fn zhidie_download_restarts_when_a_partial_response_changes_etag() {
        cut_off_transfer(true);
    }

    fn cut_off_transfer(changed_etag: bool) {
        let mut body: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
        let half = body.len() / 2;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.exe", listener.local_addr().unwrap());
        let mut served = body.clone();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for connection in 0..if changed_etag { 3 } else { 2 } {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut range = None;
                let mut if_range = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() { break; }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("range") { range = Some(value.trim().to_owned()); }
                        if name.eq_ignore_ascii_case("if-range") { if_range = Some(value.trim().to_owned()); }
                    }
                }
                requests.push((range.clone(), if_range));
                if connection == 0 {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"First\"\r\nConnection: close\r\n\r\n", served.len()).unwrap();
                    stream.write_all(&served[..half]).unwrap();
                } else if connection == 1 {
                    let start: usize = range.unwrap().trim_start_matches("bytes=").trim_end_matches('-').parse().unwrap();
                    let etag = if changed_etag { "Second" } else { "First" };
                    write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: \"{etag}\"\r\nConnection: close\r\n\r\n",
                        served.len() - start, start, served.len() - 1, served.len()).unwrap();
                    if changed_etag { served[0] ^= 0xff; } else { stream.write_all(&served[start..]).unwrap(); }
                } else {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"Second\"\r\nConnection: close\r\n\r\n", served.len()).unwrap();
                    stream.write_all(&served).unwrap();
                }
            }
            requests
        });
        let path = std::env::temp_dir().join(format!("zhidie-download-test-{}-{changed_etag}.bin", std::process::id()));
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        let client = reqwest::blocking::Client::builder().no_proxy().build().unwrap();
        let mut retried = false;
        let result = download(&client, &url, body.len() as u64, &mut file,
            Instant::now() + Duration::from_secs(60), &mut |_, retrying| retried |= retrying);
        drop(file);
        let written = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        // Fail before joining: a download that gave up early leaves the server waiting on accept.
        result.unwrap();
        let requests = server.join().unwrap();
        assert!(retried);
        let mut expected = vec![(None, None), (Some(format!("bytes={half}-")), Some("\"First\"".to_owned()))];
        if changed_etag {
            expected.push((None, None));
            body[0] ^= 0xff;
        }
        assert_eq!(requests, expected);
        assert!(written == body);
    }
}
