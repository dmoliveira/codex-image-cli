use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

const PNG_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMwaPj/HwAFQgKv8Qz/1QAAAABJRU5ErkJggg==";

#[derive(Serialize)]
struct LegacyRunPlanPayload<'a> {
    schema_version: u8,
    operation: &'a str,
    manifest_sha256: &'a str,
    output_dir: &'a str,
    format: &'a str,
    size: &'a str,
    quality: &'a str,
    confirm_high_quality: bool,
    background: &'a str,
    compression: Option<u8>,
    moderation: &'a str,
    overwrite: bool,
    timeout_seconds: u64,
    api_base_url: &'a str,
    dangerous_origin: Option<&'a str>,
    allow_insecure_localhost: bool,
    parallelism: usize,
    continue_on_error: bool,
    max_active_batches: usize,
    assets: Vec<LegacyRunPlanAsset<'a>>,
}

#[derive(Serialize)]
struct LegacyRunPlanAsset<'a> {
    id: &'a str,
    prompt: &'a str,
    output: &'a str,
}

fn legacy_run_plan_digest(
    operation: &str,
    manifest_bytes: &[u8],
    output_dir: &Path,
    api_base_url: &str,
    asset_id: &str,
    prompt: &str,
    parallelism: usize,
) -> String {
    let manifest_sha256 = format!("{:x}", Sha256::digest(manifest_bytes));
    let output_dir = output_dir.to_str().unwrap();
    let output = format!("{asset_id}.png");
    let payload = LegacyRunPlanPayload {
        schema_version: 1,
        operation,
        manifest_sha256: &manifest_sha256,
        output_dir,
        format: "png",
        size: "1024x1024",
        quality: "low",
        confirm_high_quality: false,
        background: "auto",
        compression: None,
        moderation: "auto",
        overwrite: false,
        timeout_seconds: 180,
        api_base_url,
        dangerous_origin: None,
        allow_insecure_localhost: true,
        parallelism,
        continue_on_error: false,
        max_active_batches: 1,
        assets: vec![LegacyRunPlanAsset {
            id: asset_id,
            prompt,
            output: &output,
        }],
    };
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&payload).unwrap())
    )
}

#[derive(Debug)]
struct RecordedRequest {
    path_is_correct: bool,
    authorization_was_present: bool,
    request_json: Value,
}

fn spawn_server(status: &str, body: String) -> (String, JoinHandle<RecordedRequest>) {
    spawn_server_with_request_id(status, body, "local-test-request")
}

fn spawn_server_with_request_id(
    status: &str,
    body: String,
    request_id: &str,
) -> (String, JoinHandle<RecordedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let status = status.to_owned();
    let request_id = request_id.to_owned();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: {request_id}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
        request
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_mutating_direct_server(run_file: &Path) -> (String, JoinHandle<RecordedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let run_file = run_file.to_owned();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let mut coordinator = fs::read(&run_file).unwrap();
        coordinator[0] = if coordinator[0] == b'{' { b'[' } else { b'{' };
        fs::write(&run_file, coordinator).unwrap();
        let body = format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: mutating-run-test\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
        request
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_parallel_image_server(
    expected_requests: usize,
) -> (String, JoinHandle<(Vec<RecordedRequest>, usize)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(expected_requests));
    let handle = thread::spawn({
        let requests = Arc::clone(&requests);
        let active = Arc::clone(&active);
        let max_active = Arc::clone(&max_active);
        let barrier = Arc::clone(&barrier);
        move || {
            let mut workers = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while workers.len() < expected_requests && Instant::now() < deadline {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let requests = Arc::clone(&requests);
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                let barrier = Arc::clone(&barrier);
                workers.push(thread::spawn(move || {
                    let now = active.fetch_add(1, Ordering::AcqRel) + 1;
                    max_active.fetch_max(now, Ordering::AcqRel);
                    let request = read_request(&mut stream);
                    barrier.wait();
                    let body = format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: run-direct-test\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.flush().unwrap();
                    requests.lock().unwrap().push(request);
                    active.fetch_sub(1, Ordering::AcqRel);
                }));
            }
            assert_eq!(workers.len(), expected_requests);
            for worker in workers {
                worker.join().unwrap();
            }
            let requests = Arc::try_unwrap(requests).unwrap().into_inner().unwrap();
            (requests, max_active.load(Ordering::Acquire))
        }
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_direct_overlap_server() -> (String, JoinHandle<(Vec<RecordedRequest>, usize)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let handle = thread::spawn({
        let requests = Arc::clone(&requests);
        let active = Arc::clone(&active);
        let max_active = Arc::clone(&max_active);
        move || {
            let mut workers = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(2);
            while workers.len() < 2 && Instant::now() < deadline {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let requests = Arc::clone(&requests);
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                workers.push(thread::spawn(move || {
                    let now = active.fetch_add(1, Ordering::AcqRel) + 1;
                    max_active.fetch_max(now, Ordering::AcqRel);
                    let request = read_request(&mut stream);
                    thread::sleep(Duration::from_millis(250));
                    let body = format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: direct-overlap-test\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.flush().unwrap();
                    requests.lock().unwrap().push(request);
                    active.fetch_sub(1, Ordering::AcqRel);
                }));
            }
            for worker in workers {
                worker.join().unwrap();
            }
            let requests = Arc::try_unwrap(requests).unwrap().into_inner().unwrap();
            (requests, max_active.load(Ordering::Acquire))
        }
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_batch_run_server(expected_assets: usize) -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let mut custom_ids = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while requests.len() < 4 && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let index = requests.len();
            let request = read_raw_request(&mut stream);
            if index == 0 {
                custom_ids = custom_ids_from_multipart(&request.body);
            }
            let body = match (index, request.method.as_str(), request.path.as_str()) {
                (0, "POST", "/v1/files") => r#"{"id":"file-input"}"#.to_owned(),
                (1, "POST", "/v1/batches") => r#"{"id":"batch-run","status":"validating","input_file_id":"file-input","request_counts":{"completed":0,"failed":0,"total":0}}"#.to_owned(),
                (2, "GET", "/v1/batches/batch-run") => serde_json::json!({
                    "id": "batch-run",
                    "status": "completed",
                    "input_file_id": "file-input",
                    "output_file_id": "file-output",
                    "request_counts": {"completed": expected_assets, "failed": 0, "total": expected_assets}
                })
                .to_string(),
                (3, "GET", "/v1/files/file-output/content") => custom_ids
                    .iter()
                    .map(|custom_id| {
                        serde_json::json!({
                            "custom_id": custom_id,
                            "response": {
                                "status_code": 200,
                                "body": {"data": [{"b64_json": PNG_BASE64}]}
                            }
                        })
                        .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => panic!("unexpected run Batch request {index}: {} {}", request.method, request.path),
            };
            let content_type = if index == 3 {
                "application/jsonl"
            } else {
                "application/json"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: run-batch-test\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        assert_eq!(requests.len(), 4);
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_batch_submission_server() -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while requests.len() < 3 && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let index = requests.len();
            let request = read_raw_request(&mut stream);
            let body = match (index, request.method.as_str(), request.path.as_str()) {
                (0, "POST", "/v1/files") => r#"{"id":"file-input"}"#,
                (1, "POST", "/v1/batches") => {
                    r#"{"id":"batch-cap","status":"validating","input_file_id":"file-input","request_counts":{"completed":0,"failed":0,"total":0}}"#
                }
                _ => panic!(
                    "unexpected submission request {index}: {} {}",
                    request.method, request.path
                ),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: batch-cap-test\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        assert_eq!(requests.len(), 2);
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_disconnect_server() -> (String, JoinHandle<RecordedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let _ = stream.shutdown(Shutdown::Both);
        request
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_direct_resume_failure_server() -> (String, JoinHandle<Vec<RecordedRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while requests.len() < 3 && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let request = read_request(&mut stream);
            let is_first = request.request_json["prompt"] == "first asset";
            let is_failed = request.request_json["prompt"] == "failed asset";
            let (status, body) = if is_first {
                (
                    "200 OK",
                    format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#),
                )
            } else if is_failed {
                (
                    "400 Bad Request",
                    r#"{"error":{"message":"definitive test failure"}}"#.to_owned(),
                )
            } else {
                (
                    "200 OK",
                    format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#),
                )
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: direct-resume-test\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        assert_eq!(requests.len(), 3);
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn read_request(stream: &mut TcpStream) -> RecordedRequest {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    let header_end;
    loop {
        let bytes = stream.read(&mut buffer).unwrap();
        assert!(bytes > 0, "request ended before headers");
        data.extend_from_slice(&buffer[..bytes]);
        if let Some(position) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = position + 4;
            break;
        }
        assert!(data.len() < 64 * 1024, "headers exceeded test limit");
    }
    let headers = String::from_utf8_lossy(&data[..header_end]).into_owned();
    let content_length = headers
        .lines()
        .find_map(|line| {
            line.strip_prefix("content-length: ")
                .or_else(|| line.strip_prefix("Content-Length: "))
        })
        .unwrap()
        .trim()
        .parse::<usize>()
        .unwrap();
    while data.len() < header_end + content_length {
        let bytes = stream.read(&mut buffer).unwrap();
        assert!(bytes > 0, "request ended before body");
        data.extend_from_slice(&buffer[..bytes]);
    }
    let first_line = headers.lines().next().unwrap_or_default();
    RecordedRequest {
        path_is_correct: first_line.starts_with("POST /v1/images/generations HTTP/"),
        authorization_was_present: headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("authorization: Bearer test-key")),
        request_json: serde_json::from_slice(&data[header_end..header_end + content_length])
            .unwrap(),
    }
}

fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codex-image"));
    command.stdin(Stdio::null());
    command.env(
        "XDG_STATE_HOME",
        std::env::var_os("CODEX_IMAGE_TEST_STATE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("target/cost-test-state")
            }),
    );
    command
}

// macOS commonly maps /var through a system symlink. The CLI deliberately
// rejects symlinked output-path components, so keep test outputs under the
// checked-out repository instead of the platform temporary directory.
fn safe_tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(".codex-image-test-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap()
}

#[derive(Debug)]
struct RawHttpRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

fn read_raw_request(stream: &mut TcpStream) -> RawHttpRequest {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut data = Vec::new();
    let mut buffer = [0_u8; 8192];
    let header_end;
    loop {
        let bytes = stream.read(&mut buffer).unwrap();
        assert!(bytes > 0, "request ended before headers");
        data.extend_from_slice(&buffer[..bytes]);
        if let Some(position) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = position + 4;
            break;
        }
        assert!(data.len() < 128 * 1024, "headers exceeded test limit");
    }
    let headers = String::from_utf8_lossy(&data[..header_end]).into_owned();
    let content_length = headers
        .lines()
        .find_map(|line| {
            line.strip_prefix("content-length: ")
                .or_else(|| line.strip_prefix("Content-Length: "))
        })
        .unwrap_or("0")
        .trim()
        .parse::<usize>()
        .unwrap();
    while data.len() < header_end + content_length {
        let bytes = stream.read(&mut buffer).unwrap();
        assert!(bytes > 0, "request ended before body");
        data.extend_from_slice(&buffer[..bytes]);
    }
    let first_line = headers.lines().next().unwrap_or_default();
    let mut parts = first_line.split_whitespace();
    RawHttpRequest {
        method: parts.next().unwrap_or_default().to_owned(),
        path: parts.next().unwrap_or_default().to_owned(),
        body: data[header_end..header_end + content_length].to_vec(),
    }
}

fn spawn_request_probe() -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut requests = Vec::new();
        while Instant::now() < deadline && requests.is_empty() {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    requests.push(read_raw_request(&mut stream));
                    let body =
                        r#"{"error":{"message":"unexpected request in legacy recovery test"}}"#;
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.flush().unwrap();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("request probe failed: {error}"),
            }
        }
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn custom_ids_from_multipart(body: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(body)
        .lines()
        .filter_map(|line| {
            let start = line.find('{')?;
            let end = line.rfind('}')? + 1;
            serde_json::from_str::<Value>(&line[start..end])
                .ok()?
                .get("custom_id")?
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

fn spawn_fixed_response_server(
    method: &str,
    path: &str,
    status: &str,
    body: &str,
) -> (String, JoinHandle<RawHttpRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let method = method.to_owned();
    let path = path.to_owned();
    let status = status.to_owned();
    let body = body.to_owned();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "fixed test server timed out");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("fixed test server accept failed: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        let request = read_raw_request(&mut stream);
        assert_eq!(request.method, method);
        assert_eq!(request.path, path);
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: recovery-test\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
        request
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_batch_create_overlap_server() -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while requests.len() < 2 && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let request = read_raw_request(&mut stream);
            assert_eq!(request.method, "POST");
            assert_eq!(request.path, "/v1/batches");
            let body = r#"{"id":"batch-race","status":"validating","input_file_id":"file-input","request_counts":{"completed":0,"failed":0,"total":1}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: batch-race-test\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_competing_run_batch_server(
    terminal_status: &str,
) -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let terminal_status = terminal_status.to_owned();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while requests.len() < 3 && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let index = requests.len();
            let request = read_raw_request(&mut stream);
            let (body, content_type) = match (index, request.method.as_str(), request.path.as_str()) {
                (0, "POST", "/v1/files") => (r#"{"id":"file-input"}"#.to_owned(), "application/json"),
                (1, "POST", "/v1/batches") => (
                    r#"{"id":"batch-competing","status":"validating","input_file_id":"file-input","request_counts":{"completed":0,"failed":0,"total":1}}"#.to_owned(),
                    "application/json",
                ),
                (2, "GET", "/v1/batches/batch-competing") => (
                    format!(
                        r#"{{"id":"batch-competing","status":"{terminal_status}","input_file_id":"file-input","request_counts":{{"completed":0,"failed":{},"total":1}}}}"#,
                        if terminal_status == "failed" { 1 } else { 0 }
                    ),
                    "application/json",
                ),
                _ => panic!(
                    "unexpected competing run Batch request {index}: {} {}",
                    request.method, request.path
                ),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: competing-run-batch-test\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_batch_status_failure_server() -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while requests.len() < 3 && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let index = requests.len();
            let request = read_raw_request(&mut stream);
            let (status, body) = match (index, request.method.as_str(), request.path.as_str()) {
                (0, "POST", "/v1/files") => ("200 OK", r#"{"id":"file-input"}"#),
                (1, "POST", "/v1/batches") => (
                    "200 OK",
                    r#"{"id":"batch-observe","status":"validating","input_file_id":"file-input","request_counts":{"completed":0,"failed":0,"total":1}}"#,
                ),
                (2, "GET", "/v1/batches/batch-observe") => (
                    "503 Service Unavailable",
                    r#"{"error":{"message":"status unavailable"}}"#,
                ),
                _ => panic!(
                    "unexpected status failure request {index}: {} {}",
                    request.method, request.path
                ),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: status-failure-test\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        assert_eq!(requests.len(), 3);
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_batch_server() -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    spawn_batch_server_with_second_content_status("200 OK")
}

fn spawn_batch_server_with_second_content_status(
    second_content_status: &str,
) -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let second_content_status = second_content_status.to_owned();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let mut custom_ids = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while requests.len() < 6 && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let index = requests.len();
            let request = read_raw_request(&mut stream);
            if index == 0 {
                custom_ids = custom_ids_from_multipart(&request.body);
            }
            let body = match (index, request.method.as_str(), request.path.as_str()) {
                (0, "POST", "/v1/files") => r#"{"id":"file-input"}"#.to_owned(),
                (1, "POST", "/v1/batches") => {
                    r#"{"id":"batch-test","status":"validating","input_file_id":"file-input","request_counts":{"completed":0,"failed":0,"total":0}}"#.to_owned()
                }
                (2, "GET", "/v1/batches/batch-test")
                | (3, "GET", "/v1/batches/batch-test") => {
                    r#"{"id":"batch-test","status":"completed","input_file_id":"file-input","output_file_id":"file-output","request_counts":{"completed":2,"failed":0,"total":2}}"#.to_owned()
                }
                (4, "GET", "/v1/files/file-output/content") => custom_ids
                    .iter()
                    .map(|custom_id| {
                        serde_json::json!({
                            "custom_id": custom_id,
                            "response": {
                                "status_code": 200,
                                "body": {
                                    "data": [{"b64_json": PNG_BASE64}],
                                    "usage": {
                                        "input_tokens": 10,
                                        "output_tokens": 20,
                                        "total_tokens": 30
                                    }
                                }
                            }
                        })
                        .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                (5, "GET", "/v1/files/file-output/content")
                    if second_content_status.starts_with("200") =>
                    custom_ids
                        .iter()
                        .map(|custom_id| {
                            serde_json::json!({
                                "custom_id": custom_id,
                                "response": {
                                    "status_code": 200,
                                    "body": {
                                        "data": [{"b64_json": PNG_BASE64}],
                                        "usage": {
                                            "input_tokens": 10,
                                            "output_tokens": 20,
                                            "total_tokens": 30
                                        }
                                    }
                                }
                            })
                            .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                (5, "GET", "/v1/files/file-output/content") => "{}".to_owned(),
                _ => panic!("unexpected batch request {index} {}", request.path),
            };
            let content_type = if index == 4 && second_content_status.starts_with("200") {
                "application/jsonl"
            } else {
                "application/json"
            };
            let response_status = if index == 5 {
                second_content_status.as_str()
            } else {
                "200 OK"
            };
            let response = format!(
                "HTTP/1.1 {response_status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: batch-test\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        assert_eq!(requests.len(), 6, "batch test server timed out");
        requests
    });
    (format!("http://{address}/v1"), handle)
}

fn spawn_terminal_batch_server(
    status: &str,
    output_file_id: Option<&str>,
) -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    spawn_terminal_batch_server_with_content_status(status, output_file_id, "200 OK")
}

fn spawn_terminal_batch_server_with_content_status(
    status: &str,
    output_file_id: Option<&str>,
    content_status: &str,
) -> (String, JoinHandle<Vec<RawHttpRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let status = status.to_owned();
    let output_file_id = output_file_id.map(str::to_owned);
    let content_status = content_status.to_owned();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let request_count = if output_file_id.is_some() { 4 } else { 3 };
        let mut requests = Vec::new();
        let mut custom_ids = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while requests.len() < request_count && Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let index = requests.len();
            let request = read_raw_request(&mut stream);
            if index == 0 {
                custom_ids = custom_ids_from_multipart(&request.body);
            }
            let body = match (index, request.method.as_str(), request.path.as_str()) {
                (0, "POST", "/v1/files") => r#"{"id":"file-input"}"#.to_owned(),
                (1, "POST", "/v1/batches") => {
                    r#"{"id":"batch-terminal","status":"validating","input_file_id":"file-input"}"#
                        .to_owned()
                }
                (2, "GET", "/v1/batches/batch-terminal") => {
                    let mut value = serde_json::json!({
                        "id": "batch-terminal",
                        "status": status,
                        "input_file_id": "file-input"
                    });
                    if let Some(output_file_id) = output_file_id.as_deref() {
                        value["output_file_id"] = serde_json::json!(output_file_id);
                    }
                    value.to_string()
                }
                (3, "GET", "/v1/files/file-output/content") => custom_ids
                    .iter()
                    .map(|custom_id| {
                        serde_json::json!({
                            "custom_id": custom_id,
                            "response": {
                                "status_code": 200,
                        "body": {
                            "data": [{"b64_json": PNG_BASE64}],
                            "usage": {
                                "input_tokens": 10,
                                "output_tokens": 20,
                                "total_tokens": 30
                            }
                        }
                            }
                        })
                        .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => panic!(
                    "unexpected terminal batch request {index}: {} {}",
                    request.method, request.path
                ),
            };
            let content_type = if index == 3 {
                if content_status.starts_with("200") {
                    "application/jsonl"
                } else {
                    "application/json"
                }
            } else {
                "application/json"
            };
            let response_status = if index == 3 {
                content_status.as_str()
            } else {
                "200 OK"
            };
            let body = if index == 3 && !content_status.starts_with("200") {
                "{}".to_owned()
            } else {
                body
            };
            let request_id = if index == 3 {
                "content-test"
            } else {
                "terminal-test"
            };
            let response = format!(
                "HTTP/1.1 {response_status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nX-Request-ID: {request_id}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            requests.push(request);
        }
        assert_eq!(
            requests.len(),
            request_count,
            "terminal test server timed out"
        );
        requests
    });
    (format!("http://{address}/v1"), handle)
}

#[cfg(unix)]
fn fake_codex_script(directory: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = directory.join("fake-codex");
    fs::write(
        &script,
        r##"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "codex-cli fake"
  exit 0
fi
if [ "$1" = "login" ]; then
  echo "Logged in using ChatGPT"
  exit 0
fi
if [ "$1" = "exec" ]; then
  if [ "${FAKE_CODEX_MODE:-success}" = "fail" ]; then exit 9; fi
  if [ "${FAKE_CODEX_MODE:-success}" = "hang" ]; then
    (sleep 10) &
    wait
  fi
  request=""
  for argument in "$@"; do request="$argument"; done
  request_path=$(printf '%s\n' "$request" | sed -n 's/.*request at \([^ ]*\).*/\1/p' | sed 's/[.]$//')
  request=$(cat "$request_path")
  printf '%s' "$request" > "$FAKE_CODEX_REQUEST"
  path=$(printf '%s\n' "$request" | sed -n 's/.*"artifact_path":"\([^"]*\)".*/\1/p')
  if [ -z "$path" ]; then exit 3; fi
  if [ -n "${OPENAI_API_KEY:-}" ]; then exit 4; fi
  if [ "${FAKE_CODEX_MODE:-success}" = "symlink" ]; then
    exec ln -s "$FAKE_CODEX_IMAGE" "$path"
  fi
  exec cp "$FAKE_CODEX_IMAGE" "$path"
fi
exit 2
"##,
    )
    .unwrap();
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(&script, permissions).unwrap();
    script
}

#[cfg(unix)]
#[test]
fn codex_provider_uses_fake_structured_request_without_api_key() {
    let fixture_dir = safe_tempdir();
    let fixture = fixture_dir.path().join("fixture.png");
    let fixture_image = STANDARD.decode(PNG_BASE64).unwrap();
    fs::write(&fixture, &fixture_image).unwrap();
    let request_log = fixture_dir.path().join("request.txt");
    let codex = fake_codex_script(fixture_dir.path());
    let output_dir = safe_tempdir();
    let output = command()
        .env("CODEX_CLI_PATH", &codex)
        .env("FAKE_CODEX_IMAGE", &fixture)
        .env("FAKE_CODEX_REQUEST", &request_log)
        .env("OPENAI_API_KEY", "must-not-reach-codex")
        .args([
            "generate",
            "--prompt",
            "quoted \"prompt\"\n日本語",
            "--output-dir",
            output_dir.path().to_str().unwrap(),
            "--name",
            "fox",
            "--size",
            "1024x1024",
            "--quality",
            "high",
            "--confirm-high-quality",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["request"]["provider"], "codex");
    assert!(report["request"].get("model").is_none());
    assert!(report.get("cost_preview").is_none());
    assert!(report["http"].get("status").is_none());
    assert_eq!(
        fs::read(output_dir.path().join("fox.png")).unwrap(),
        fixture_image
    );
    let instruction = fs::read_to_string(request_log).unwrap();
    let request: Value = serde_json::from_str(instruction.lines().last().unwrap()).unwrap();
    assert_eq!(request["prompt"], "quoted \"prompt\"\n日本語");
    assert_eq!(request["size"], "1024x1024");
    assert_eq!(request["quality"], "high");
}

#[cfg(unix)]
#[test]
fn codex_rejects_symlinks_and_oversized_artifacts_before_publication() {
    for (mode, code) in [
        ("symlink", "codex_image_missing"),
        ("oversized", "image_too_large"),
    ] {
        let workspace = safe_tempdir();
        let fixture = workspace.path().join("fixture.png");
        if mode == "symlink" {
            fs::write(&fixture, STANDARD.decode(PNG_BASE64).unwrap()).unwrap();
        } else {
            fs::File::create(&fixture)
                .unwrap()
                .set_len(32 * 1024 * 1024 + 1)
                .unwrap();
        }
        let output = command()
            .env("TMPDIR", workspace.path())
            .env("CODEX_CLI_PATH", fake_codex_script(workspace.path()))
            .env("FAKE_CODEX_MODE", mode)
            .env("FAKE_CODEX_IMAGE", &fixture)
            .env("FAKE_CODEX_REQUEST", workspace.path().join("request.txt"))
            .args(["generate", "--prompt", "test", "--name", "fox", "--json"])
            .arg("--output-dir")
            .arg(workspace.path())
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(6), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["error"]["code"], code);
        assert_eq!(report["error"]["automatic_retry_safe"], false);
        assert_eq!(report["request"]["attempted"], true);
        assert!(!workspace.path().join("fox.png").exists());
    }
}

#[test]
fn request_file_resolves_structured_generation_parameters() {
    let directory = safe_tempdir();
    let request_file = directory.path().join("request.json");
    fs::write(
        &request_file,
        r#"{"schema_version":1,"prompt":"structured prompt","provider":"api","n":1,"format":"png","size":"1024x1024","quality":"high"}"#,
    )
    .unwrap();
    let output = command()
        .args([
            "generate",
            "--request-file",
            request_file.to_str().unwrap(),
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "request",
            "--dry-run",
            "--confirm-high-quality",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["request"]["provider"], "api");
    assert_eq!(report["request"]["model"], "gpt-image-2.6-flare");
}

#[test]
fn request_file_without_provider_uses_codex_default() {
    let directory = safe_tempdir();
    let request_file = directory.path().join("request.json");
    fs::write(
        &request_file,
        r#"{"schema_version":1,"prompt":"subscription default"}"#,
    )
    .unwrap();

    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--request-file",
            request_file.to_str().unwrap(),
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "request",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["request"]["provider"], "codex");
    assert!(report["request"].get("model").is_none());
    assert!(report.get("cost_preview").is_none());
    assert!(!directory.path().join("request.png").exists());
}

#[test]
fn request_file_rejects_unknown_fields_and_stdin() {
    let directory = safe_tempdir();
    let request_file = directory.path().join("unknown.json");
    fs::write(
        &request_file,
        r#"{"schema_version":1,"prompt":"x","unexpected":"nope"}"#,
    )
    .unwrap();
    let unknown = command()
        .args([
            "generate",
            "--request-file",
            request_file.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&unknown.stdout).unwrap();
    assert_eq!(report["error"]["code"], "request_file_invalid_json");

    let stdin_request = command()
        .args(["generate", "--request-file", "-", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert_eq!(stdin_request.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&stdin_request.stdout).unwrap();
    assert_eq!(report["error"]["code"], "request_file_stdin_not_supported");
}

#[cfg(unix)]
#[test]
fn codex_timeout_reports_non_retryable_process_metadata() {
    let fixture_dir = safe_tempdir();
    let codex = fake_codex_script(fixture_dir.path());
    let output_dir = safe_tempdir();
    let output = command()
        .env("CODEX_CLI_PATH", &codex)
        .env("FAKE_CODEX_MODE", "hang")
        .args([
            "generate",
            "--provider",
            "codex",
            "--prompt",
            "timeout test",
            "--output-dir",
            output_dir.path().to_str().unwrap(),
            "--name",
            "timeout",
            "--timeout-seconds",
            "1",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "codex_generation_timeout");
    assert_eq!(report["error"]["process_timed_out"], true);
    assert_eq!(report["error"]["automatic_retry_safe"], false);
}

#[test]
fn generate_writes_a_valid_png_from_a_loopback_mock() {
    let body = format!(
        r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}],"usage":{{"input_tokens":10,"output_tokens":20,"total_tokens":30}}}}"#
    );
    let (url, server) = spawn_server("200 OK", body);
    let directory = safe_tempdir();

    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "a small fox",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "fox",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{:?}", output);
    assert!(output.stderr.is_empty());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "success");
    assert_eq!(report["request"]["request_id"], "local-test-request");
    let image = std::fs::read(directory.path().join("fox.png")).unwrap();
    assert!(image.starts_with(b"\x89PNG\r\n\x1a\n"));

    let request = server.join().unwrap();
    assert!(request.path_is_correct);
    assert!(request.authorization_was_present);
    assert_eq!(request.request_json["model"], "gpt-image-2.6-flare");
    assert_eq!(request.request_json["n"], 1);
    assert_eq!(request.request_json["size"], "1024x1024");
    assert_eq!(request.request_json["quality"], "low");
}

#[test]
fn generate_rejects_corrupt_png_with_a_valid_signature_before_publishing() {
    let corrupt_png = STANDARD.encode(b"\x89PNG\r\n\x1a\nnot-a-decodable-image");
    let body = format!(r#"{{"data":[{{"b64_json":"{corrupt_png}"}}]}}"#);
    let (url, server) = spawn_server("200 OK", body);
    let directory = safe_tempdir();

    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "a small fox",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "corrupt",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(6), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "corrupt_image");
    assert!(!directory.path().join("corrupt.png").exists());
    let request = server.join().unwrap();
    assert!(request.path_is_correct);
    assert!(request.authorization_was_present);
}

#[test]
fn live_api_usage_is_recorded_without_pricing_custom_origins() {
    let body = format!(
        r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}],"usage":{{"input_tokens":10,"output_tokens":20,"total_tokens":30}}}}"#
    );
    let (url, server) = spawn_server("200 OK", body);
    let directory = safe_tempdir();
    let state_dir = directory.path().join("state");

    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .env("XDG_STATE_HOME", &state_dir)
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "account this image",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "accounted",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(server.join().unwrap().path_is_correct);

    let report_output = command()
        .env_remove("OPENAI_API_KEY")
        .env("XDG_STATE_HOME", &state_dir)
        .args(["cost", "--period", "all", "--per-request", "--json"])
        .output()
        .unwrap();
    assert!(report_output.status.success(), "{report_output:?}");
    let report: Value = serde_json::from_slice(&report_output.stdout).unwrap();
    assert_eq!(report["status"], "cost_report");
    assert_eq!(report["totals"]["requests"], 1);
    assert_eq!(report["totals"]["images"], 1);
    assert_eq!(report["totals"]["priced_requests"], 0);
    assert_eq!(report["totals"]["unpriced_requests"], 1);
    assert_eq!(report["totals"]["estimate_coverage"], "partial");
    assert_eq!(report["requests"][0]["transport"], "live");
    assert_eq!(report["requests"][0]["usage"]["input_tokens"], 10);
    assert!(report["requests"][0]["estimated_usd"].is_null());
}

#[test]
fn dry_run_does_not_connect_or_require_a_key() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let directory = safe_tempdir();

    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "draft only",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--prefix",
            "draft",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "dry_run");
    assert_eq!(report["request"]["provider"], "api");
    assert_eq!(report["request"]["attempted"], false);
    assert_eq!(report["cost_preview"]["status"], "unavailable");
    assert_eq!(report["cost_preview"]["reason"], "custom_endpoint_unpriced");
    assert_eq!(report["cost_preview"]["scope"], "output_only");
    assert_eq!(report["cost_preview"]["total_cost_status"], "unknown");
    assert!(!directory.path().join("draft.png").exists());
    listener.set_nonblocking(true).unwrap();
    assert!(
        listener.accept().is_err(),
        "dry run made a network connection"
    );
}

#[test]
fn canonical_dry_run_includes_non_binding_output_cost_preview() {
    let directory = safe_tempdir();
    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "estimate this",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--prefix",
            "estimate",
            "--n",
            "2",
            "--size",
            "1024x1024",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "dry_run");
    assert_eq!(report["cost_preview"]["status"], "unavailable");
    assert_eq!(report["cost_preview"]["scope"], "output_only");
    assert_eq!(report["cost_preview"]["total_cost_status"], "unknown");
    assert_eq!(report["cost_preview"]["transport"], "live");
    assert_eq!(report["cost_preview"]["image_count"], 2);
    assert_eq!(
        report["cost_preview"]["reason"],
        "model_output_token_estimate_unavailable"
    );
    assert!(!directory.path().join("estimate-01.png").exists());

    let text = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "estimate this",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--prefix",
            "estimate-text",
            "--n",
            "1",
            "--size",
            "1024x1024",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    assert!(String::from_utf8_lossy(&text.stdout)
        .contains("output-only estimate unavailable (model_output_token_estimate_unavailable)"));
}

#[test]
fn dry_run_rejects_invalid_endpoint_and_output_plan_without_a_key() {
    let directory = safe_tempdir();
    let invalid_endpoint = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "invalid endpoint",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "endpoint",
            "--api-base-url",
            "https://api.openai.com/v1?unsafe=1",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(invalid_endpoint.status.code(), Some(2));
    let endpoint_report: Value = serde_json::from_slice(&invalid_endpoint.stdout).unwrap();
    assert_eq!(endpoint_report["error"]["code"], "unsafe_api_base_url");
    assert_eq!(endpoint_report["request"]["attempted"], false);

    fs::write(directory.path().join("taken.png"), b"keep").unwrap();
    let collision = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "planned collision",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "taken",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(collision.status.code(), Some(3));
    let collision_report: Value = serde_json::from_slice(&collision.stdout).unwrap();
    assert_eq!(collision_report["error"]["code"], "output_path_exists");
    assert_eq!(
        fs::read(directory.path().join("taken.png")).unwrap(),
        b"keep"
    );
}

#[test]
fn batch_dry_run_rejects_output_collision_without_creating_a_job() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    fs::write(output_dir.join("taken.png"), b"keep").unwrap();
    let job_file = directory.path().join("batch-job.json");
    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "planned batch collision",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--name",
            "taken",
            "--job-file",
            job_file.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "output_path_exists");
    assert!(!job_file.exists());
    assert_eq!(fs::read(output_dir.join("taken.png")).unwrap(), b"keep");
}

#[test]
fn batch_submit_requires_explicit_api_provider() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join("implicit-batch-job.json");

    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "batch",
            "submit",
            "--prompt",
            "do not submit without explicit API selection",
            "--n",
            "2",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--name",
            "implicit",
            "--job-file",
            job_file.to_str().unwrap(),
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "batch_provider_unsupported");
    assert!(!job_file.exists());
}

#[test]
fn high_quality_dry_run_reports_unknown_token_cost_without_confirmation() {
    let directory = safe_tempdir();
    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "high quality plan",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "high",
            "--size",
            "1024x1024",
            "--quality",
            "high",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "dry_run");
    assert_eq!(report["request"]["provider"], "api");
    assert_eq!(report["cost_preview"]["status"], "unavailable");
    assert_eq!(
        report["cost_preview"]["reason"],
        "model_output_token_estimate_unavailable"
    );
    assert_eq!(report["request"]["model"], "gpt-image-2.6-flare");
    assert!(!directory.path().join("high.png").exists());
}

#[test]
fn collision_stops_before_the_mock_receives_a_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let directory = safe_tempdir();
    std::fs::write(directory.path().join("taken.png"), b"keep me").unwrap();

    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "do not call the server",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "taken",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "preflight_error");
    assert_eq!(
        std::fs::read(directory.path().join("taken.png")).unwrap(),
        b"keep me"
    );
    listener.set_nonblocking(true).unwrap();
    assert!(
        listener.accept().is_err(),
        "preflight failure made a request"
    );
}

#[test]
fn disconnected_post_is_indeterminate_and_is_not_retried() {
    let (url, server) = spawn_disconnect_server();
    let directory = safe_tempdir();
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "one request only",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "one",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(5));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "outcome_indeterminate");
    assert_eq!(report["error"]["automatic_retry_safe"], false);
    let request = server.join().unwrap();
    assert!(request.path_is_correct);
}

#[test]
fn server_error_does_not_reflect_the_api_key() {
    let body = r#"{"error":{"code":"invalid_api_key","message":"test-key"}}"#.to_owned();
    let (url, server) = spawn_server_with_request_id("401 Unauthorized", body, "test-key");
    let directory = safe_tempdir();
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "safe error",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "error",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(4));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("test-key"));
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["error"]["code"], "api_rejected");
    assert!(report["request"].get("request_id").is_none());
    let request = server.join().unwrap();
    assert!(request.authorization_was_present);
}

#[test]
fn batch_upload_missing_files_write_scope_is_actionable_without_echoing_server_body() {
    let body = r#"{"error":{"message":"Missing scopes: api.files.write; tenant detail must not be echoed","type":"invalid_request_error","code":null}}"#;
    let (url, server) = spawn_fixed_response_server("POST", "/v1/files", "401 Unauthorized", body);
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join("files-scope-job.json");

    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "files scope diagnostic",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--prefix",
            "scope",
            "--n",
            "1",
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("tenant detail must not be echoed"));
    assert!(!stdout.contains("test-key"));
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["status"], "api_rejected");
    assert_eq!(report["error"]["code"], "api_files_write_scope_missing");
    assert_eq!(report["error"]["automatic_retry_safe"], false);
    assert!(report["error"]["message"]
        .as_str()
        .unwrap()
        .contains("api.files.write"));
    assert_eq!(report["http"]["status"], 401);
    let request = server.join().unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/files");
}

#[test]
fn direct_generation_keeps_files_scope_text_as_a_generic_api_rejection() {
    let body = r#"{"error":{"message":"Missing scopes: api.files.write","type":"invalid_request_error","code":null}}"#.to_owned();
    let (url, server) = spawn_server("401 Unauthorized", body);
    let directory = safe_tempdir();

    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "scope text is not a Batch upload",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "scope",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "api_rejected");
    assert!(!report["error"]["message"]
        .as_str()
        .unwrap()
        .contains("api.files.write"));
    let request = server.join().unwrap();
    assert!(request.path_is_correct);
}

#[test]
fn redirect_is_refused_without_following_it() {
    let (url, server) = spawn_server("302 Found", "{}".to_owned());
    let directory = safe_tempdir();
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "do not follow redirects",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "redirect",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(5));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "outcome_indeterminate");
    assert_eq!(report["error"]["code"], "redirect_outcome_unknown");
    assert_eq!(report["error"]["automatic_retry_safe"], false);
    assert!(!directory.path().join("redirect.png").exists());
    let request = server.join().unwrap();
    assert!(request.path_is_correct);
}

#[test]
fn malformed_multi_image_response_publishes_no_partial_files() {
    let body = format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}},{{"b64_json":"not-base64"}}]}}"#);
    let (url, server) = spawn_server("200 OK", body);
    let directory = safe_tempdir();
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "all or no files",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--prefix",
            "pair",
            "--n",
            "2",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(6));
    assert!(!directory.path().join("pair-01.png").exists());
    assert!(!directory.path().join("pair-02.png").exists());
    let request = server.join().unwrap();
    assert_eq!(request.request_json["n"], 2);
}

#[test]
fn ai_help_reports_operation_specific_models_and_quality_support() {
    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args(["ai-help", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let help: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(help["required"]["environment"]
        .as_str()
        .unwrap()
        .contains("Codex CLI for default generation"));
    assert!(help["safe_template"]
        .as_str()
        .unwrap()
        .contains("generate --prompt"));
    assert!(!help["safe_template"]
        .as_str()
        .unwrap()
        .contains("--provider api"));
    assert!(help["batch_template"]
        .as_str()
        .unwrap()
        .contains("--provider api"));
    let models = help["model_capabilities"].as_array().unwrap();
    assert_eq!(models[0]["model"], "gpt-image-2.6-flare");
    assert!(models[0]["default_for"]
        .as_array()
        .unwrap()
        .contains(&Value::String("generate --provider api".to_owned())));
    assert!(models[0]["unsupported_endpoints"]
        .as_array()
        .unwrap()
        .contains(&Value::String("Batch".to_owned())));
    assert_eq!(models[1]["model"], "gpt-image-2.5-flare");
    assert!(models[1]["supported_quality"]
        .as_array()
        .unwrap()
        .contains(&Value::String("xhigh".to_owned())));
    assert_eq!(models[2]["model"], "gpt-image-2");
    assert_eq!(models[2]["legacy_recovery_only"], true);
}

#[test]
fn doctor_and_missing_codex_are_machine_safe_and_non_interactive() {
    let fake_dir = safe_tempdir();
    let fake_codex = fake_codex_script(fake_dir.path());
    let doctor = command()
        .env("CODEX_CLI_PATH", &fake_codex)
        .env_remove("OPENAI_API_KEY")
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(doctor.status.success());
    assert!(doctor.stderr.is_empty());
    let doctor_report: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(doctor_report["status"], "local_configuration_ready");
    assert_eq!(doctor_report["checks"][0]["name"], "CODEX_CLI");
    assert_eq!(doctor_report["checks"][1]["status"], "logged_in");

    let directory = safe_tempdir();
    let missing_key = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "generate",
            "--provider",
            "api",
            "--prompt",
            "no key request",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--name",
            "no-key",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(missing_key.status.code(), Some(2));
    assert!(missing_key.stderr.is_empty());
    let report: Value = serde_json::from_slice(&missing_key.stdout).unwrap();
    assert_eq!(report["error"]["code"], "missing_api_key");
    assert_eq!(report["request"]["attempted"], false);
    assert!(!directory.path().join("no-key.png").exists());
}

#[test]
fn clap_parse_failure_respects_the_json_contract() {
    let output = command()
        .args([
            "generate", "--prompt", "bad enum", "--format", "gif", "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], 4);
    assert_eq!(report["status"], "usage_error");
    assert_eq!(report["error"]["code"], "cli_parse_error");
    assert_eq!(report["request"]["attempted"], false);
}

#[test]
fn cancelled_batch_without_output_is_a_terminal_empty_success() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join("cancelled-job.json");
    let (url, server) = spawn_terminal_batch_server("cancelled", None);

    let submitted = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "cancel me",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--name",
            "cancelled",
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");

    let retrieved = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(retrieved.status.success(), "{retrieved:?}");
    let report: Value = serde_json::from_slice(&retrieved.stdout).unwrap();
    assert_eq!(report["status"], "cancelled");
    assert_eq!(report["remote_status"], "cancelled");
    assert!(report["outputs"].as_array().unwrap().is_empty());
    assert_eq!(report["http"]["status"], 200);
    assert_eq!(report["request"]["request_id"], "terminal-test");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests
        .iter()
        .all(|request| !request.path.contains("content")));

    let saved: Value = serde_json::from_slice(&fs::read(&job_file).unwrap()).unwrap();
    assert_eq!(saved["state"], "cancelled");

    let repeated = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(repeated.status.success(), "{repeated:?}");
    let repeated_report: Value = serde_json::from_slice(&repeated.stdout).unwrap();
    assert_eq!(repeated_report["status"], "cancelled");
    assert_eq!(repeated_report["request"]["attempted"], false);

    let costs = command()
        .env_remove("OPENAI_API_KEY")
        .args(["cost", "--period", "all", "--per-request", "--json"])
        .output()
        .unwrap();
    assert!(costs.status.success(), "{costs:?}");
    let cost_report: Value = serde_json::from_slice(&costs.stdout).unwrap();
    let operation = cost_report["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|request| {
            request["operation_id"]
                .as_str()
                .is_some_and(|operation_id| {
                    operation_id.contains(saved["job_id"].as_str().unwrap())
                })
        })
        .unwrap();
    assert_eq!(operation["outcome"], "unknown");
    assert_eq!(operation["finalized"], true);
    assert!(operation["estimated_usd"].is_null());
}

#[test]
fn completed_batch_without_output_is_a_terminal_batch_failure() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join("completed-job.json");
    let (url, server) = spawn_terminal_batch_server("completed", None);

    let submitted = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "complete without output",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--name",
            "completed",
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");

    let retrieved = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(retrieved.status.code(), Some(10), "{retrieved:?}");
    let report: Value = serde_json::from_slice(&retrieved.stdout).unwrap();
    assert_eq!(report["status"], "batch_failed");
    assert_eq!(report["error"]["code"], "batch_output_missing");
    assert_eq!(report["http"]["status"], 200);
    assert_eq!(report["request"]["request_id"], "terminal-test");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests
        .iter()
        .all(|request| !request.path.contains("content")));
}

#[test]
fn completed_batch_status_without_output_exposes_inspection_action() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join("completed-status-job.json");
    let (url, server) = spawn_terminal_batch_server("completed", None);

    let submitted = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "complete without output",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--name",
            "completed",
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");

    let status = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "status",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["status"], "completed");
    assert_eq!(
        report["next_action"],
        "inspect the Batch status, request counts, and error file"
    );

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
}

fn assert_terminal_batch_with_output(status: &str) {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join(format!("{status}-job.json"));
    let (url, server) = spawn_terminal_batch_server(status, Some("file-output"));

    let submitted = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            status,
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--name",
            status,
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");

    let retrieved = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(retrieved.status.success(), "{retrieved:?}");
    let report: Value = serde_json::from_slice(&retrieved.stdout).unwrap();
    assert_eq!(report["status"], "retrieved");
    assert_eq!(report["remote_status"], "retrieved");
    assert_eq!(report["outputs"].as_array().unwrap().len(), 1);
    assert_eq!(report["request"]["request_id"], "content-test");
    assert!(output_dir.join(format!("{status}.png")).exists());
    assert_eq!(server.join().unwrap().len(), 4);
}

#[test]
fn expired_batch_with_output_publishes_available_results() {
    assert_terminal_batch_with_output("expired");
}

#[test]
fn failed_batch_with_output_publishes_available_results() {
    assert_terminal_batch_with_output("failed");
}

#[test]
fn batch_output_reservation_failure_keeps_content_response_metadata() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    fs::write(output_dir.join("collision.png"), b"keep me").unwrap();
    let job_file = directory.path().join("collision-job.json");
    let (url, server) = spawn_terminal_batch_server("completed", Some("file-output"));

    let submitted = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "collision after remote work",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--name",
            "collision",
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");

    let retrieved = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(retrieved.status.code(), Some(3), "{retrieved:?}");
    let report: Value = serde_json::from_slice(&retrieved.stdout).unwrap();
    assert_eq!(report["error"]["code"], "output_path_exists");
    assert_eq!(report["http"]["status"], 200);
    assert_eq!(report["request"]["request_id"], "content-test");
    assert_eq!(
        fs::read(output_dir.join("collision.png")).unwrap(),
        b"keep me"
    );
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests
        .iter()
        .any(|request| request.path.contains("content")));
}

#[test]
fn unavailable_batch_output_is_persisted_as_terminal_failure() {
    for (content_status, expected_code) in [
        ("404 Not Found", "batch_output_unavailable"),
        ("410 Gone", "batch_output_expired"),
    ] {
        let directory = safe_tempdir();
        let output_dir = directory.path().join("images");
        fs::create_dir(&output_dir).unwrap();
        let job_file = directory.path().join(format!(
            "unavailable-{}.json",
            content_status[..3].replace(' ', "")
        ));
        let (url, server) = spawn_terminal_batch_server_with_content_status(
            "completed",
            Some("file-output"),
            content_status,
        );

        let submitted = command()
            .env("OPENAI_API_KEY", "test-key")
            .args([
                "batch",
                "submit",
                "--provider",
                "api",
                "--prompt",
                "unavailable output",
                "--output-dir",
                output_dir.to_str().unwrap(),
                "--name",
                "unavailable",
                "--job-file",
                job_file.to_str().unwrap(),
                "--api-base-url",
                &url,
                "--allow-insecure-localhost",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(submitted.status.success(), "{submitted:?}");

        let retrieved = command()
            .env("OPENAI_API_KEY", "test-key")
            .args([
                "batch",
                "retrieve",
                "--job-file",
                job_file.to_str().unwrap(),
                "--allow-insecure-localhost",
                "--json",
            ])
            .output()
            .unwrap();
        assert_eq!(retrieved.status.code(), Some(10), "{retrieved:?}");
        let report: Value = serde_json::from_slice(&retrieved.stdout).unwrap();
        assert_eq!(report["error"]["code"], expected_code);
        assert_eq!(
            report["http"]["status"],
            content_status[..3].parse::<u16>().unwrap()
        );
        assert_eq!(report["request"]["request_id"], "content-test");
        assert_eq!(report["remote_status"], "completed");
        assert_eq!(server.join().unwrap().len(), 4);
        let saved: Value = serde_json::from_slice(&fs::read(&job_file).unwrap()).unwrap();
        assert_eq!(saved["state"], "failed");
    }
}

fn assert_publishing_output_unavailable_preserves_the_local_recovery_journal(
    content_status: &str,
    expected_code: &str,
) {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    fs::write(output_dir.join("fox-01.png"), b"old-one").unwrap();
    fs::write(output_dir.join("fox-02.png"), b"old-two").unwrap();
    let job_file = directory.path().join("publishing-unavailable-job.json");
    let (url, server) = spawn_batch_server_with_second_content_status(content_status);

    let submitted = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "publishing output unavailable",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--prefix",
            "fox",
            "--n",
            "2",
            "--overwrite",
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");

    let status = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "status",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");

    let retrieved = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(retrieved.status.success(), "{retrieved:?}");

    let mut publishing_job: Value = serde_json::from_slice(&fs::read(&job_file).unwrap()).unwrap();
    publishing_job["state"] = serde_json::json!("publishing");
    fs::write(
        &job_file,
        serde_json::to_vec_pretty(&publishing_job).unwrap(),
    )
    .unwrap();
    fs::remove_file(output_dir.join("fox-01.png")).unwrap();

    let unavailable = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(unavailable.status.code(), Some(10), "{unavailable:?}");
    let report: Value = serde_json::from_slice(&unavailable.stdout).unwrap();
    assert_eq!(report["error"]["code"], expected_code);
    assert_eq!(
        report["http"]["status"],
        content_status[..3].parse::<u16>().unwrap()
    );
    let saved: Value = serde_json::from_slice(&fs::read(&job_file).unwrap()).unwrap();
    assert_eq!(saved["state"], "publishing");
    assert!(saved["publishing"].is_object());
    assert_eq!(saved["retained_artifacts"].as_array().unwrap().len(), 2);
    assert_eq!(server.join().unwrap().len(), 6);
}

#[test]
fn publishing_output_expiry_preserves_the_local_recovery_journal() {
    for (content_status, expected_code) in [
        ("404 Not Found", "batch_output_unavailable"),
        ("410 Gone", "batch_output_expired"),
    ] {
        assert_publishing_output_unavailable_preserves_the_local_recovery_journal(
            content_status,
            expected_code,
        );
    }
}

#[test]
fn batch_submit_status_and_retrieve_publish_in_order() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    fs::write(output_dir.join("fox-01.png"), b"old-one").unwrap();
    fs::write(output_dir.join("fox-02.png"), b"old-two").unwrap();
    let job_file = directory.path().join("batch-job.json");
    let (url, server) = spawn_batch_server();

    let submitted = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "batch fox",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--prefix",
            "fox",
            "--n",
            "2",
            "--overwrite",
            "--job-file",
            job_file.to_str().unwrap(),
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");
    let submitted_report: Value = serde_json::from_slice(&submitted.stdout).unwrap();
    assert_eq!(submitted_report["status"], "validating");
    assert_eq!(submitted_report["batch_id"], "batch-test");
    assert_eq!(submitted_report["http"]["status"], 200);
    assert_eq!(submitted_report["request"]["request_id"], "batch-test");
    assert_eq!(
        submitted_report["request_counts"],
        serde_json::json!({"completed": 0, "failed": 0, "total": 0})
    );
    assert_eq!(
        submitted_report["next_action"],
        "run batch status or batch retrieve with this job file"
    );
    let job_body = fs::read_to_string(&job_file).unwrap();
    assert!(!job_body.contains("batch fox"));

    let status = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "status",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let status_report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status_report["status"], "completed");
    assert_eq!(
        status_report["request_counts"],
        serde_json::json!({"completed": 2, "failed": 0, "total": 2})
    );
    assert_eq!(
        status_report["next_action"],
        "run batch retrieve to publish available results"
    );

    let retrieved = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(retrieved.status.success(), "{retrieved:?}");
    let retrieved_report: Value = serde_json::from_slice(&retrieved.stdout).unwrap();
    assert_eq!(retrieved_report["status"], "retrieved");
    assert_eq!(
        retrieved_report["request_counts"],
        serde_json::json!({"completed": 2, "failed": 0, "total": 2})
    );
    assert!(output_dir.join("fox-01.png").exists());
    assert!(output_dir.join("fox-02.png").exists());
    assert_eq!(
        retrieved_report["retained_artifacts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let original_retained = retrieved_report["retained_artifacts"]
        .as_array()
        .unwrap()
        .clone();

    let repeated = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(repeated.status.success(), "{repeated:?}");
    let repeated_report: Value = serde_json::from_slice(&repeated.stdout).unwrap();
    assert_eq!(repeated_report["status"], "retrieved");
    assert_eq!(
        repeated_report["retained_artifacts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let mut crashed_job: Value =
        serde_json::from_str(&fs::read_to_string(&job_file).unwrap()).unwrap();
    crashed_job["state"] = serde_json::json!("publishing");
    crashed_job["retained_artifacts"] = crashed_job["publishing"]["retained_artifacts"].clone();
    fs::write(&job_file, serde_json::to_vec_pretty(&crashed_job).unwrap()).unwrap();
    fs::remove_file(output_dir.join("fox-01.png")).unwrap();
    let recovered = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "retrieve",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(recovered.status.success(), "{recovered:?}");
    let recovered_report: Value = serde_json::from_slice(&recovered.stdout).unwrap();
    assert_eq!(recovered_report["status"], "retrieved");
    assert!(output_dir.join("fox-01.png").exists());
    let recovered_retained = recovered_report["retained_artifacts"].as_array().unwrap();
    assert_eq!(recovered_retained.len(), original_retained.len());
    for artifact in &original_retained {
        assert!(recovered_retained.contains(artifact));
    }
    let saved: Value = serde_json::from_slice(&fs::read(&job_file).unwrap()).unwrap();
    assert_eq!(
        saved["publishing"]["retained_artifacts"]
            .as_array()
            .unwrap(),
        recovered_retained
    );

    let cancel = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "batch",
            "cancel",
            "--job-file",
            job_file.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(cancel.status.code(), Some(3));
    let cancel_report: Value = serde_json::from_slice(&cancel.stdout).unwrap();
    assert_eq!(cancel_report["error"]["code"], "batch_already_terminal");

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 6);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1/files");
    let batch_input = String::from_utf8_lossy(&requests[0].body);
    assert!(batch_input.contains("purpose"));
    assert!(batch_input.contains("\"quality\":\"low\""));
    assert!(batch_input.contains("\"size\":\"1024x1024\""));
    assert!(batch_input.contains("\"model\":\"gpt-image-2.5-flare\""));
    assert_eq!(requests[1].path, "/v1/batches");
    assert_eq!(requests[2].path, "/v1/batches/batch-test");
    assert_eq!(requests[3].path, "/v1/batches/batch-test");
    assert_eq!(requests[4].path, "/v1/files/file-output/content");
}

#[test]
fn batch_rejects_more_than_the_local_image_limit_before_network() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let directory = safe_tempdir();
    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "batch",
            "submit",
            "--provider",
            "api",
            "--prompt",
            "too many",
            "--output-dir",
            directory.path().to_str().unwrap(),
            "--n",
            "9",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "invalid_image_count");
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "invalid batch connected to API");
}

#[test]
fn batch_request_file_resolves_during_dry_run_without_a_key() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let request_file = directory.path().join("request.json");
    fs::write(
        &request_file,
        serde_json::json!({
            "schema_version": 1,
            "prompt": "batch request file",
            "provider": "api",
            "n": 2,
            "format": "png",
            "size": "1024x1024",
            "quality": "low"
        })
        .to_string(),
    )
    .unwrap();
    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "batch",
            "submit",
            "--request-file",
            request_file.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--prefix",
            "request-file",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "dry_run");
    assert_eq!(report["outputs"].as_array().unwrap().len(), 2);
    assert_eq!(report["request"]["model"], "gpt-image-2.5-flare");
    assert_eq!(report["cost_preview"]["status"], "unavailable");
    assert_eq!(report["cost_preview"]["transport"], "batch");
    assert_eq!(
        report["cost_preview"]["reason"],
        "model_output_token_estimate_unavailable"
    );
}

#[test]
fn batch_recover_resumes_only_the_confirmed_input_uploaded_state() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join("recover-job.json");
    let (url, server) = spawn_fixed_response_server(
        "POST",
        "/v1/batches",
        "200 OK",
        r#"{"id":"batch-recovered","status":"validating","input_file_id":"file-input"}"#,
    );
    let job = serde_json::json!({
        "schema_version": 7,
        "revision": 0,
        "job_id": "job-recover",
        "state_path": job_file.to_str().unwrap(),
        "state": "input_uploaded",
        "provider": "api",
        "model": "gpt-image-2",
        "api_base_url": url,
        "output_dir": output_dir,
        "output_names": ["fox.png"],
        "overwrite": false,
        "format": "png",
        "image_count": 1,
        "quality": "low",
        "size": "auto",
        "background": "auto",
        "moderation": "auto",
        "custom_ids": ["job-recover-00"],
        "input_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
        "input_bytes": 1,
        "input_file_id": "file-input",
        "batch_id": null,
        "output_file_id": null,
        "error_file_id": null,
        "remote_status": null,
        "request_counts": null,
        "publishing": null,
        "retained_artifacts": [],
        "created_at": 0,
        "updated_at": 0
    });
    fs::write(&job_file, serde_json::to_vec_pretty(&job).unwrap()).unwrap();

    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "batch",
            "recover",
            "--job-file",
            job_file.to_str().unwrap(),
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["batch_id"], "batch-recovered");
    assert_eq!(report["status"], "validating");
    let request = server.join().unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/batches");
    let saved: Value = serde_json::from_slice(&fs::read(&job_file).unwrap()).unwrap();
    assert_eq!(saved["state"], "submitted");
}

#[test]
fn batch_recover_malformed_observations_keep_response_metadata() {
    let cases = [
        (
            "upload_outcome_unknown",
            None,
            vec!["--input-file-id", "file-input"],
            "GET",
            "/v1/files/file-input",
            "batch_input_file_invalid",
            9,
            "upload_outcome_unknown",
        ),
        (
            "create_outcome_unknown",
            Some("file-input"),
            vec!["--batch-id", "batch-recover"],
            "GET",
            "/v1/batches/batch-recover",
            "batch_status_invalid",
            9,
            "create_outcome_unknown",
        ),
        (
            "input_uploaded",
            Some("file-input"),
            Vec::new(),
            "POST",
            "/v1/batches",
            "batch_create_invalid",
            6,
            "create_outcome_unknown",
        ),
    ];

    for (
        state,
        input_file_id,
        recovery_args,
        method,
        path,
        expected_code,
        expected_exit,
        expected_state,
    ) in cases
    {
        let directory = safe_tempdir();
        let output_dir = directory.path().join("images");
        fs::create_dir(&output_dir).unwrap();
        let job_file = directory.path().join("recover-malformed-job.json");
        let (url, server) = spawn_fixed_response_server(method, path, "200 OK", "{}");
        let job = serde_json::json!({
            "schema_version": 7,
            "revision": 0,
            "job_id": "job-recover-malformed",
            "state_path": job_file.to_str().unwrap(),
            "state": state,
            "provider": "api",
            "model": "gpt-image-2",
            "api_base_url": url,
            "output_dir": output_dir,
            "output_names": ["fox.png"],
            "overwrite": false,
            "format": "png",
            "image_count": 1,
            "quality": "low",
            "size": "auto",
            "background": "auto",
            "moderation": "auto",
            "custom_ids": ["job-recover-malformed-00"],
            "input_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "input_bytes": 1,
            "input_file_id": input_file_id,
            "batch_id": null,
            "output_file_id": null,
            "error_file_id": null,
            "remote_status": null,
            "request_counts": null,
            "publishing": null,
            "retained_artifacts": [],
            "created_at": 0,
            "updated_at": 0
        });
        fs::write(&job_file, serde_json::to_vec_pretty(&job).unwrap()).unwrap();

        let mut args = vec![
            "batch".to_owned(),
            "recover".to_owned(),
            "--job-file".to_owned(),
            job_file.to_str().unwrap().to_owned(),
            "--allow-insecure-localhost".to_owned(),
            "--json".to_owned(),
        ];
        args.extend(recovery_args.into_iter().map(str::to_owned));
        let output = command()
            .env("OPENAI_API_KEY", "test-key")
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(expected_exit), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["error"]["code"], expected_code);
        assert_eq!(report["http"]["status"], 200);
        assert_eq!(report["request"]["request_id"], "recovery-test");
        assert_eq!(server.join().unwrap().method, method);
        let saved: Value = serde_json::from_slice(&fs::read(&job_file).unwrap()).unwrap();
        assert_eq!(saved["state"], expected_state);
    }
}

#[test]
fn batch_recover_rejects_hard_linked_job_alias_before_create() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let job_file = directory.path().join("recover-race-job.json");
    let alias = directory.path().join("recover-race-alias.json");
    let (url, server) = spawn_batch_create_overlap_server();
    let job = serde_json::json!({
        "schema_version": 7,
        "revision": 0,
        "job_id": "job-recover-race",
        "state_path": job_file.to_str().unwrap(),
        "state": "input_uploaded",
        "provider": "api",
        "model": "gpt-image-2",
        "api_base_url": url,
        "output_dir": output_dir,
        "output_names": ["fox.png"],
        "overwrite": false,
        "format": "png",
        "image_count": 1,
        "quality": "low",
        "size": "auto",
        "background": "auto",
        "moderation": "auto",
        "custom_ids": ["job-recover-race-00"],
        "input_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
        "input_bytes": 1,
        "input_file_id": "file-input",
        "batch_id": null,
        "output_file_id": null,
        "error_file_id": null,
        "remote_status": null,
        "request_counts": null,
        "publishing": null,
        "retained_artifacts": [],
        "created_at": 0,
        "updated_at": 0
    });
    fs::write(&job_file, serde_json::to_vec_pretty(&job).unwrap()).unwrap();
    fs::hard_link(&job_file, &alias).unwrap();

    let args_for = |path: &Path| {
        vec![
            "batch".to_owned(),
            "recover".to_owned(),
            "--job-file".to_owned(),
            path.to_str().unwrap().to_owned(),
            "--allow-insecure-localhost".to_owned(),
            "--json".to_owned(),
        ]
    };
    let alias_args = args_for(&alias);
    let alias_output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(&alias_args)
        .output()
        .unwrap();
    assert_eq!(alias_output.status.code(), Some(3), "{alias_output:?}");
    let alias_report: Value = serde_json::from_slice(&alias_output.stdout).unwrap();
    assert_eq!(alias_report["error"]["code"], "job_file_hard_linked");
    fs::remove_file(&alias).unwrap();

    let original_output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(args_for(&job_file))
        .output()
        .unwrap();
    assert!(original_output.status.success(), "{original_output:?}");
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn run_direct_requires_plan_approval_and_bounds_parallel_requests() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(
        &manifest,
        "{\"id\":\"one\",\"prompt\":\"first asset\"}\n{\"id\":\"two\",\"prompt\":\"second asset\"}\n",
    )
    .unwrap();
    let (url, server) = spawn_parallel_image_server(2);
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "2",
            "--max-assets",
            "2",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_report["status"], "dry_run");
    assert_eq!(plan_report["schema_version"], 2);
    assert_eq!(plan_report["model"], "gpt-image-2.6-flare");
    assert_eq!(plan_report["total_assets"], 2);
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    assert_eq!(digest.len(), 64);
    assert!(!String::from_utf8_lossy(&plan.stdout).contains("first asset"));

    let run_file = directory.path().join("run.json");
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-concurrency",
            "2",
            "--max-assets",
            "2",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "success");
    assert_eq!(report["succeeded_assets"], 2);
    assert_eq!(report["assets"][0]["state"], "succeeded");
    assert_eq!(report["assets"][1]["state"], "succeeded");
    assert!(output_dir.join("one.png").exists());
    assert!(output_dir.join("two.png").exists());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("first asset"));
    assert!(!String::from_utf8_lossy(&fs::read(&run_file).unwrap()).contains("first asset"));
    let (requests, max_active) = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        max_active >= 2,
        "the requested parallelism was not exercised: max_active={max_active}"
    );
    assert!(requests
        .iter()
        .all(|request| request.request_json["quality"] == "low"
            && request.request_json["model"] == "gpt-image-2.6-flare"));
}

#[test]
fn run_direct_serializes_competing_coordinators_for_one_run_file() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(
        &manifest,
        "{\"id\":\"one\",\"prompt\":\"first asset\"}\n{\"id\":\"two\",\"prompt\":\"second asset\"}\n",
    )
    .unwrap();
    let (url, server) = spawn_direct_overlap_server();
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "2",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_report["schema_version"], 2);
    assert_eq!(plan_report["model"], "gpt-image-2.6-flare");
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("run.json");
    let args = vec![
        "run".to_owned(),
        "direct".to_owned(),
        "--manifest".to_owned(),
        manifest.to_str().unwrap().to_owned(),
        "--output-dir".to_owned(),
        output_dir.to_str().unwrap().to_owned(),
        "--run-file".to_owned(),
        run_file.to_str().unwrap().to_owned(),
        "--approve-plan".to_owned(),
        digest,
        "--max-concurrency".to_owned(),
        "1".to_owned(),
        "--max-assets".to_owned(),
        "2".to_owned(),
        "--api-base-url".to_owned(),
        url.clone(),
        "--allow-insecure-localhost".to_owned(),
        "--json".to_owned(),
    ];
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args(&args)
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(50));
    let second = command()
        .env("OPENAI_API_KEY", "test-key")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args(&args)
        .spawn()
        .unwrap();
    let first_output = first.wait_with_output().unwrap();
    let second_output = second.wait_with_output().unwrap();
    assert!(first_output.status.success(), "{first_output:?}");
    assert!(second_output.status.success(), "{second_output:?}");
    let first_report: Value = serde_json::from_slice(&first_output.stdout).unwrap();
    let second_report: Value = serde_json::from_slice(&second_output.stdout).unwrap();
    assert_eq!(first_report["status"], "success");
    assert_eq!(second_report["status"], "success");
    assert!(output_dir.join("one.png").exists());
    assert!(output_dir.join("two.png").exists());
    let (requests, max_active) = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        max_active, 1,
        "competing coordinators exceeded the run limit"
    );
}

#[test]
fn run_direct_rejects_hard_linked_run_file_alias_before_network() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let (url, server) = spawn_server(
        "200 OK",
        format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#),
    );
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_report["schema_version"], 2);
    assert_eq!(plan_report["model"], "gpt-image-2.6-flare");
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("run.json");
    let output = output_dir.join("one.png");
    fs::write(&output, b"collision").unwrap();
    let initial = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(initial.status.code(), Some(3), "{initial:?}");
    let initial_report: Value = serde_json::from_slice(&initial.stdout).unwrap();
    assert_eq!(initial_report["error"]["code"], "output_collision");
    fs::remove_file(output).unwrap();

    let alias = directory.path().join("run-alias.json");
    fs::hard_link(&run_file, &alias).unwrap();
    let alias_output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            alias.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(alias_output.status.code(), Some(3), "{alias_output:?}");
    let alias_report: Value = serde_json::from_slice(&alias_output.stdout).unwrap();
    assert_eq!(alias_report["error"]["code"], "run_file_hard_linked");
    fs::remove_file(alias).unwrap();

    let original_output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(original_output.status.success(), "{original_output:?}");
    let request = server.join().unwrap();
    assert!(request.path_is_correct);
}

#[test]
fn run_direct_rejects_a_stale_single_link_alias_before_network() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let (url, server) = spawn_server(
        "200 OK",
        format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#),
    );
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("run.json");
    let output = output_dir.join("one.png");
    fs::write(&output, b"collision").unwrap();
    let initial = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(initial.status.code(), Some(3), "{initial:?}");
    fs::remove_file(output).unwrap();

    let alias = directory.path().join("stale-run-alias.json");
    fs::hard_link(&run_file, &alias).unwrap();
    fs::remove_file(&run_file).unwrap();
    let alias_output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            alias.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(alias_output.status.code(), Some(3), "{alias_output:?}");
    let alias_report: Value = serde_json::from_slice(&alias_output.stdout).unwrap();
    assert_eq!(alias_report["error"]["code"], "run_file_alias");

    fs::rename(&alias, &run_file).unwrap();
    let original = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(original.status.success(), "{original:?}");
    assert!(server.join().unwrap().path_is_correct);
}

#[test]
fn run_direct_does_not_retry_an_unknown_post_on_resume() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(
        &manifest,
        "{\"id\":\"one\",\"prompt\":\"uncertain asset\"}\n",
    )
    .unwrap();
    let (url, server) = spawn_disconnect_server();
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--max-assets",
            "1",
            "--max-concurrency",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap();
    let run_file = directory.path().join("run.json");
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            digest,
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(5), "{first:?}");
    assert!(server.join().unwrap().path_is_correct);

    let resumed = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            digest,
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(5), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["status"], "outcome_unknown");
    assert_eq!(report["assets"][0]["state"], "outcome_unknown");
}

#[test]
fn run_direct_propagates_a_coordinator_change_during_dispatch() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let run_file = directory.path().join("run.json");
    let (url, server) = spawn_mutating_direct_server(&run_file);
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            plan_report["plan_digest"].as_str().unwrap(),
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "run_state_changed");
    assert_eq!(report["error"]["automatic_retry_safe"], false);
    assert_eq!(report["request"]["request_id"], "mutating-run-test");
    assert_eq!(report["http"]["status"], 200);
    assert!(report["possibly_modified_paths"]
        .as_array()
        .unwrap()
        .iter()
        .any(|path| path.as_str().unwrap().ends_with("one.png")));
    assert!(server.join().unwrap().path_is_correct);
}

#[test]
fn run_direct_resume_skips_completed_prefix_and_dispatches_planned_suffix() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(
        &manifest,
        "{\"id\":\"one\",\"prompt\":\"first asset\"}\n{\"id\":\"two\",\"prompt\":\"failed asset\"}\n{\"id\":\"three\",\"prompt\":\"third asset\"}\n",
    )
    .unwrap();
    let (url, first_server) = spawn_direct_resume_failure_server();
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "3",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("run.json");
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-concurrency",
            "1",
            "--max-assets",
            "3",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(10), "{first:?}");
    let first_report: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(first_report["status"], "partial_success");
    assert_eq!(first_report["assets"][0]["state"], "succeeded");
    assert_eq!(first_report["assets"][1]["state"], "failed");
    assert_eq!(first_report["assets"][2]["state"], "not_started");
    let resumed = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-concurrency",
            "1",
            "--max-assets",
            "3",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(10), "{resumed:?}");
    let resumed_report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(resumed_report["assets"][0]["state"], "succeeded");
    assert_eq!(resumed_report["assets"][1]["state"], "failed");
    assert_eq!(resumed_report["assets"][2]["state"], "succeeded");
    assert!(output_dir.join("three.png").exists());
    let requests = first_server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].request_json["prompt"], "third asset");
}

#[test]
fn run_direct_fails_closed_when_an_asset_sidecar_is_missing() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let (url, server) = spawn_server(
        "200 OK",
        format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#),
    );
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap();
    let run_file = directory.path().join("run.json");
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            digest,
            "--max-concurrency",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(first.status.success(), "{first:?}");
    assert!(server.join().unwrap().path_is_correct);

    let sidecar = run_file
        .with_file_name("run.json.assets")
        .join("asset-00000000.json");
    fs::remove_file(sidecar).unwrap();
    let resumed = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            digest,
            "--max-concurrency",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(3), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["error"]["code"], "run_state_incomplete");
}

#[test]
fn run_direct_migrates_legacy_coordinator_state_before_resume() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let (url, server) = spawn_server(
        "200 OK",
        format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#),
    );
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("run.json");
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-concurrency",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(first.status.success(), "{first:?}");
    assert!(server.join().unwrap().path_is_correct);

    let sidecar_dir = run_file.with_file_name("run.json.assets");
    let sidecar = sidecar_dir.join("asset-00000000.json");
    let mut legacy: Value = serde_json::from_slice(&fs::read(&run_file).unwrap()).unwrap();
    let asset: Value = serde_json::from_slice(&fs::read(sidecar).unwrap()).unwrap();
    legacy["schema_version"] = Value::from(1);
    legacy["assets"] = Value::Array(vec![asset]);
    fs::write(&run_file, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    fs::remove_dir_all(sidecar_dir).unwrap();

    let resumed = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-concurrency",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["assets"][0]["state"], "succeeded");
    let migrated: Value = serde_json::from_slice(&fs::read(&run_file).unwrap()).unwrap();
    assert_eq!(migrated["schema_version"], 2);
    assert!(run_file
        .with_file_name("run.json.assets")
        .join("asset-00000000.json")
        .is_file());
}

#[test]
fn legacy_direct_run_recovers_state_without_dispatching_again() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    let manifest_bytes = b"{\"id\":\"one\",\"prompt\":\"legacy asset\"}\n";
    fs::write(&manifest, manifest_bytes).unwrap();
    let (url, server) = spawn_request_probe();
    let digest = legacy_run_plan_digest(
        "run.direct",
        manifest_bytes,
        &output_dir,
        &url,
        "one",
        "legacy asset",
        1,
    );
    let run_file = directory.path().join("run.json");
    let manifest_sha256 = format!("{:x}", Sha256::digest(manifest_bytes));
    fs::write(
        &run_file,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": 1,
            "operation": "run.direct",
            "plan_digest": digest,
            "manifest_sha256": manifest_sha256,
            "output_dir": output_dir,
            "state_path": run_file,
            "assets": [{
                "id": "one",
                "output": "one.png",
                "state": "planned",
                "request_id": null,
                "http_status": null,
                "outputs": [],
                "retained_artifacts": [],
                "possibly_modified_paths": [],
                "error": null
            }],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap(),
    )
    .unwrap();

    let resumed = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-concurrency",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(10), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["model"], "gpt-image-2");
    assert_eq!(report["plan_digest"], digest);
    assert_eq!(report["status"], "stopped");
    assert_eq!(report["assets"][0]["state"], "not_started");
    assert!(report["next_action"]
        .as_str()
        .unwrap()
        .contains("recovery-only"));
    assert_eq!(server.join().unwrap().len(), 0);
}

#[test]
fn legacy_direct_run_preserves_schema_two_sidecar_outcomes() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    let manifest_bytes = b"{\"id\":\"one\",\"prompt\":\"legacy asset\"}\n";
    fs::write(&manifest, manifest_bytes).unwrap();
    let (url, server) = spawn_server(
        "200 OK",
        format!(r#"{{"data":[{{"b64_json":"{PNG_BASE64}"}}]}}"#),
    );
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--max-concurrency",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let run_file = directory.path().join("run.json");
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            plan_report["plan_digest"].as_str().unwrap(),
            "--max-concurrency",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(first.status.success(), "{first:?}");
    let request = server.join().unwrap();
    assert!(request.path_is_correct);
    assert_eq!(request.request_json["model"], "gpt-image-2.6-flare");

    let digest = legacy_run_plan_digest(
        "run.direct",
        manifest_bytes,
        &output_dir,
        &url,
        "one",
        "legacy asset",
        1,
    );
    let mut state: Value = serde_json::from_slice(&fs::read(&run_file).unwrap()).unwrap();
    assert_eq!(state["schema_version"], 2);
    state["plan_digest"] = Value::String(digest.clone());
    fs::write(&run_file, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let resumed = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--max-concurrency",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["model"], "gpt-image-2");
    assert_eq!(report["status"], "success");
    assert_eq!(report["assets"][0]["state"], "succeeded");
    assert!(output_dir.join("one.png").is_file());
}

#[test]
fn legacy_batch_run_skips_unstarted_shard_even_with_output_collision() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    fs::write(output_dir.join("one.png"), b"existing output").unwrap();
    let manifest = directory.path().join("assets.jsonl");
    let manifest_bytes = b"{\"id\":\"one\",\"prompt\":\"legacy asset\"}\n";
    fs::write(&manifest, manifest_bytes).unwrap();
    let (url, server) = spawn_request_probe();
    let digest = legacy_run_plan_digest(
        "run.batch",
        manifest_bytes,
        &output_dir,
        &url,
        "one",
        "legacy asset",
        1,
    );
    let run_file = directory.path().join("run.json");
    let shard_file = directory.path().join("run.shard-00000.json");
    let manifest_sha256 = format!("{:x}", Sha256::digest(manifest_bytes));
    fs::write(
        &run_file,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": 1,
            "operation": "run.batch",
            "plan_digest": digest,
            "manifest_sha256": manifest_sha256,
            "output_dir": output_dir,
            "state_path": run_file,
            "shards": [{
                "index": 0,
                "asset_ids": ["one"],
                "job_file": shard_file,
                "state": "planned",
                "batch_id": null,
                "remote_status": null,
                "error": null
            }],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap(),
    )
    .unwrap();

    let resumed = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "batch",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--shard-size",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(10), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["model"], "gpt-image-2");
    assert_eq!(report["plan_digest"], digest);
    assert_eq!(report["status"], "stopped");
    assert_eq!(report["shards"][0]["state"], "not_started");
    assert!(report["next_action"]
        .as_str()
        .unwrap()
        .contains("recovery-only"));
    assert!(!shard_file.exists());
    assert_eq!(server.join().unwrap().len(), 0);
}

#[test]
fn legacy_batch_run_observes_only_child_with_parent_model() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    let manifest_bytes = b"{\"id\":\"one\",\"prompt\":\"legacy asset\"}\n";
    fs::write(&manifest, manifest_bytes).unwrap();
    let (url, server) = spawn_fixed_response_server(
        "GET",
        "/v1/batches/batch-legacy",
        "200 OK",
        r#"{"id":"batch-legacy","status":"in_progress","input_file_id":"file-legacy","request_counts":{"completed":0,"failed":0,"total":1}}"#,
    );
    let digest = legacy_run_plan_digest(
        "run.batch",
        manifest_bytes,
        &output_dir,
        &url,
        "one",
        "legacy asset",
        1,
    );
    let run_file = directory.path().join("run.json");
    let shard_file = directory.path().join("run.shard-00000.json");
    let manifest_sha256 = format!("{:x}", Sha256::digest(manifest_bytes));
    let asset = codex_image_cli::manifest::ManifestAsset {
        id: "one".to_owned(),
        prompt: "legacy asset".to_owned(),
        stem: "one".to_owned(),
    };
    let generation = codex_image_cli::cli::GenerateArgs {
        request_file: None,
        provider: Some(codex_image_cli::cli::Provider::Api),
        prompt: Some("legacy asset".to_owned()),
        prompt_file: None,
        n: 1,
        output_dir: output_dir.clone(),
        name: Some("one".to_owned()),
        prefix: None,
        format: codex_image_cli::cli::OutputFormat::Png,
        size: "1024x1024".to_owned(),
        quality: codex_image_cli::cli::Quality::Low,
        confirm_high_quality: false,
        background: codex_image_cli::cli::Background::Auto,
        compression: None,
        moderation: codex_image_cli::cli::Moderation::Auto,
        overwrite: false,
        dry_run: false,
        timeout_seconds: 180,
        api_base_url: url.clone(),
        dangerously_allow_api_key_to: None,
        allow_insecure_localhost: true,
    };
    let custom_ids = vec!["job-legacy-00".to_owned()];
    let (input_sha256, input_bytes) = codex_image_cli::batch::input_fingerprint_for_model(
        &generation,
        &[asset],
        &custom_ids,
        "gpt-image-2",
    )
    .unwrap();
    fs::write(
        &shard_file,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": codex_image_cli::batch::JOB_SCHEMA_VERSION,
            "revision": 0,
            "job_id": "job-legacy",
            "state_path": shard_file,
            "state": "submitted",
            "provider": "api",
            "model": "gpt-image-2",
            "api_base_url": url,
            "output_dir": output_dir,
            "output_names": ["one.png"],
            "overwrite": false,
            "format": "png",
            "image_count": 1,
            "quality": "low",
            "size": "1024x1024",
            "background": "auto",
            "compression": null,
            "moderation": "auto",
            "custom_ids": custom_ids,
            "input_sha256": input_sha256,
            "input_bytes": input_bytes,
            "input_file_id": "file-legacy",
            "batch_id": "batch-legacy",
            "output_file_id": null,
            "error_file_id": null,
            "remote_status": "in_progress",
            "request_counts": null,
            "publishing": null,
            "retained_artifacts": [],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &run_file,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": 1,
            "operation": "run.batch",
            "plan_digest": digest,
            "manifest_sha256": manifest_sha256,
            "output_dir": output_dir,
            "state_path": run_file,
            "shards": [{
                "index": 0,
                "asset_ids": ["one"],
                "job_file": shard_file,
                "state": "submitted",
                "batch_id": "batch-legacy",
                "remote_status": "in_progress",
                "error": null
            }],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap(),
    )
    .unwrap();

    let resumed = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "batch",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--shard-size",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(8), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["model"], "gpt-image-2");
    assert_eq!(report["plan_digest"], digest);
    assert_eq!(report["status"], "pending");
    assert_eq!(report["shards"][0]["remote_status"], "in_progress");
    let request = server.join().unwrap();
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/v1/batches/batch-legacy");
}

#[test]
fn run_direct_rejects_a_mutated_manifest_before_network() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"original\"}\n").unwrap();
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--max-assets",
            "1",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap();
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"mutated\"}\n").unwrap();
    let output = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            directory.path().join("run.json").to_str().unwrap(),
            "--approve-plan",
            digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error"]["code"], "plan_digest_mismatch");
}

#[test]
fn run_batch_shards_manifest_and_resume_without_duplicate_post() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(
        &manifest,
        "{\"id\":\"one\",\"prompt\":\"batch asset one\"}\n{\"id\":\"two\",\"prompt\":\"batch asset two\"}\n{\"id\":\"three\",\"prompt\":\"batch asset three\"}\n{\"id\":\"four\",\"prompt\":\"batch asset four\"}\n{\"id\":\"five\",\"prompt\":\"batch asset five\"}\n{\"id\":\"six\",\"prompt\":\"batch asset six\"}\n{\"id\":\"seven\",\"prompt\":\"batch asset seven\"}\n{\"id\":\"eight\",\"prompt\":\"batch asset eight\"}\n",
    )
    .unwrap();
    let (url, server) = spawn_batch_run_server(8);
    let common = [
        "--manifest",
        manifest.to_str().unwrap(),
        "--output-dir",
        output_dir.to_str().unwrap(),
        "--max-assets",
        "8",
        "--shard-size",
        "8",
        "--max-active-batches",
        "1",
        "--wait",
        "--max-wait-seconds",
        "30",
        "--poll-interval-seconds",
        "1",
        "--api-base-url",
        &url,
        "--allow-insecure-localhost",
    ];
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args(["run", "batch"])
        .args(common)
        .args(["--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_report["schema_version"], 2);
    assert_eq!(plan_report["model"], "gpt-image-2.5-flare");
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("batch-run.json");
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "batch"])
        .args(common)
        .args([
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "success");
    assert_eq!(report["succeeded_assets"], 8);
    assert_eq!(report["shards"][0]["state"], "succeeded");
    for name in [
        "one", "two", "three", "four", "five", "six", "seven", "eight",
    ] {
        assert!(output_dir.join(format!("{name}.png")).exists());
    }
    assert!(!String::from_utf8_lossy(&fs::read(&run_file).unwrap()).contains("batch asset"));

    let resumed = command()
        .env_remove("OPENAI_API_KEY")
        .args(["run", "batch"])
        .args(common)
        .args([
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    let resumed_report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(resumed_report["status"], "success");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        String::from_utf8_lossy(&requests[0].body).contains("\"model\":\"gpt-image-2.5-flare\"")
    );
}

#[test]
fn run_batch_limits_remote_submissions_without_waiting() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    let records = (1..=10)
        .map(|index| format!("{{\"id\":\"asset-{index:02}\",\"prompt\":\"asset {index}\"}}"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&manifest, format!("{records}\n")).unwrap();
    let (url, server) = spawn_batch_submission_server();
    let common = [
        "--manifest",
        manifest.to_str().unwrap(),
        "--output-dir",
        output_dir.to_str().unwrap(),
        "--max-assets",
        "10",
        "--shard-size",
        "5",
        "--max-active-batches",
        "1",
        "--api-base-url",
        &url,
        "--allow-insecure-localhost",
    ];
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args(["run", "batch"])
        .args(common)
        .args(["--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("batch-cap-run.json");
    let output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "batch"])
        .args(common)
        .args([
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(8), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "pending");
    assert_eq!(report["pending_assets"], 5);
    assert_eq!(report["not_started_assets"], 5);
    assert_eq!(report["shards"][0]["state"], "pending");
    assert_eq!(report["shards"][1]["state"], "not_started");
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn run_batch_blocks_new_submissions_after_status_observation_failure() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(
        &manifest,
        "{\"id\":\"one\",\"prompt\":\"first asset\"}\n{\"id\":\"two\",\"prompt\":\"second asset\"}\n",
    )
    .unwrap();
    let (url, server) = spawn_batch_status_failure_server();
    let common = [
        "--manifest",
        manifest.to_str().unwrap(),
        "--output-dir",
        output_dir.to_str().unwrap(),
        "--max-assets",
        "2",
        "--shard-size",
        "1",
        "--max-active-batches",
        "1",
        "--api-base-url",
        &url,
        "--allow-insecure-localhost",
    ];
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args(["run", "batch"])
        .args(common)
        .args(["--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let digest = serde_json::from_slice::<Value>(&plan.stdout).unwrap()["plan_digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_file = directory.path().join("batch-observation-run.json");
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "batch"])
        .args(common)
        .args([
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(8), "{first:?}");
    let resumed = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "batch"])
        .args(common)
        .args([
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(9), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["error"]["code"], "batch_observation_server_error");
    let state: Value = serde_json::from_slice(&fs::read(&run_file).unwrap()).unwrap();
    assert_eq!(state["shards"][0]["state"], "submitted");
    assert_eq!(state["shards"][1]["state"], "planned");
    assert!(state["shards"][0]["error"].is_object());
    let requests = server.join().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.method == "POST")
            .count(),
        2
    );
}

#[test]
fn run_batch_serializes_competing_coordinators_without_duplicate_submission() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(
        &manifest,
        "{\"id\":\"one\",\"prompt\":\"first asset\"}\n{\"id\":\"two\",\"prompt\":\"second asset\"}\n",
    )
    .unwrap();
    let (url, server) = spawn_competing_run_batch_server("in_progress");
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "batch",
            "--parallelism",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "2",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("batch-run.json");
    let args = vec![
        "run".to_owned(),
        "batch".to_owned(),
        "--manifest".to_owned(),
        manifest.to_str().unwrap().to_owned(),
        "--output-dir".to_owned(),
        output_dir.to_str().unwrap().to_owned(),
        "--run-file".to_owned(),
        run_file.to_str().unwrap().to_owned(),
        "--approve-plan".to_owned(),
        digest,
        "--shard-size".to_owned(),
        "1".to_owned(),
        "--max-active-batches".to_owned(),
        "1".to_owned(),
        "--max-assets".to_owned(),
        "2".to_owned(),
        "--api-base-url".to_owned(),
        url,
        "--allow-insecure-localhost".to_owned(),
        "--json".to_owned(),
    ];
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args(&args)
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(50));
    let second = command()
        .env("OPENAI_API_KEY", "test-key")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args(&args)
        .spawn()
        .unwrap();
    let first_output = first.wait_with_output().unwrap();
    let second_output = second.wait_with_output().unwrap();
    assert_eq!(first_output.status.code(), Some(8), "{first_output:?}");
    assert!(
        matches!(second_output.status.code(), Some(5 | 8)),
        "{second_output:?}"
    );
    let requests = server.join().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.method == "POST" && request.path == "/v1/files")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.method == "POST" && request.path == "/v1/batches")
            .count(),
        1
    );
    assert!(requests.len() <= 3);
}

#[test]
fn run_batch_reconciles_a_submitted_child_after_coordinator_state_gap() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let (url, server) = spawn_competing_run_batch_server("in_progress");
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "batch",
            "--parallelism",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            &url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let digest = serde_json::from_slice::<Value>(&plan.stdout).unwrap()["plan_digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_file = directory.path().join("batch-run.json");
    let args = vec![
        "run".to_owned(),
        "batch".to_owned(),
        "--manifest".to_owned(),
        manifest.to_str().unwrap().to_owned(),
        "--output-dir".to_owned(),
        output_dir.to_str().unwrap().to_owned(),
        "--run-file".to_owned(),
        run_file.to_str().unwrap().to_owned(),
        "--approve-plan".to_owned(),
        digest,
        "--shard-size".to_owned(),
        "1".to_owned(),
        "--max-active-batches".to_owned(),
        "1".to_owned(),
        "--max-assets".to_owned(),
        "1".to_owned(),
        "--api-base-url".to_owned(),
        url,
        "--allow-insecure-localhost".to_owned(),
        "--json".to_owned(),
    ];
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(&args)
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(8), "{first:?}");
    let mut state: Value = serde_json::from_slice(&fs::read(&run_file).unwrap()).unwrap();
    state["shards"][0]["state"] = Value::String("submitting".to_owned());
    fs::write(&run_file, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let resumed = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(&args)
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(8), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["status"], "pending");
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn run_batch_marks_terminal_remote_failures_in_no_wait_status() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let (url, server) = spawn_competing_run_batch_server("failed");
    let common = [
        "--manifest",
        manifest.to_str().unwrap(),
        "--output-dir",
        output_dir.to_str().unwrap(),
        "--max-assets",
        "1",
        "--shard-size",
        "1",
        "--max-active-batches",
        "1",
        "--api-base-url",
        &url,
        "--allow-insecure-localhost",
    ];
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args(["run", "batch"])
        .args(common)
        .args(["--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let digest = serde_json::from_slice::<Value>(&plan.stdout).unwrap()["plan_digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_file = directory.path().join("batch-run.json");
    let first = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "batch"])
        .args(common)
        .args([
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(8), "{first:?}");
    let resumed = command()
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "batch"])
        .args(common)
        .args([
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(resumed.status.code(), Some(10), "{resumed:?}");
    let report: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["failed_assets"], 1);
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn run_batch_rejects_hard_linked_coordinator_before_upload() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let api_url = "http://127.0.0.1:9/v1";
    let plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "batch",
            "--parallelism",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            api_url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(plan.status.success(), "{plan:?}");
    let plan_report: Value = serde_json::from_slice(&plan.stdout).unwrap();
    let digest = plan_report["plan_digest"].as_str().unwrap().to_owned();
    let run_file = directory.path().join("batch-run.json");
    let output = output_dir.join("one.png");
    fs::write(&output, b"collision").unwrap();
    let initial = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "batch",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            run_file.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--shard-size",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            api_url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(initial.status.code(), Some(3), "{initial:?}");
    fs::remove_file(output).unwrap();

    let alias = directory.path().join("batch-run-alias.json");
    fs::hard_link(&run_file, &alias).unwrap();
    let alias_output = command()
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "run",
            "batch",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--run-file",
            alias.to_str().unwrap(),
            "--approve-plan",
            &digest,
            "--shard-size",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--api-base-url",
            api_url,
            "--allow-insecure-localhost",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(alias_output.status.code(), Some(3), "{alias_output:?}");
    let alias_report: Value = serde_json::from_slice(&alias_output.stdout).unwrap();
    assert_eq!(alias_report["error"]["code"], "run_file_hard_linked");
}

#[cfg(unix)]
#[test]
fn run_rejects_distinct_non_utf8_state_paths_before_network() {
    let directory = safe_tempdir();
    let output_dir = directory.path().join("images");
    fs::create_dir(&output_dir).unwrap();
    let manifest = directory.path().join("assets.jsonl");
    fs::write(&manifest, "{\"id\":\"one\",\"prompt\":\"one asset\"}\n").unwrap();
    let invalid_one = directory
        .path()
        .join(OsString::from_vec(b"run-\x80.json".to_vec()));
    let invalid_two = directory
        .path()
        .join(OsString::from_vec(b"run-\x81.json".to_vec()));
    assert_eq!(invalid_one.to_string_lossy(), invalid_two.to_string_lossy());

    let direct_plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "1",
            "--json",
        ])
        .output()
        .unwrap();
    let direct_digest = serde_json::from_slice::<Value>(&direct_plan.stdout).unwrap()
        ["plan_digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let direct = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "direct",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--approve-plan",
            &direct_digest,
            "--max-assets",
            "1",
            "--json",
        ])
        .arg("--run-file")
        .arg(&invalid_one)
        .output()
        .unwrap();
    assert_eq!(direct.status.code(), Some(3), "{direct:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&direct.stdout).unwrap()["error"]["code"],
        "run_file_unavailable"
    );

    let batch_plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--mode",
            "batch",
            "--parallelism",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--json",
        ])
        .output()
        .unwrap();
    let batch_digest = serde_json::from_slice::<Value>(&batch_plan.stdout).unwrap()["plan_digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let batch = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "batch",
            "--manifest",
            manifest.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--approve-plan",
            &batch_digest,
            "--shard-size",
            "1",
            "--max-active-batches",
            "1",
            "--max-assets",
            "1",
            "--json",
        ])
        .arg("--run-file")
        .arg(&invalid_two)
        .output()
        .unwrap();
    assert_eq!(batch.status.code(), Some(3), "{batch:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&batch.stdout).unwrap()["error"]["code"],
        "run_file_unavailable"
    );

    let invalid_output = directory
        .path()
        .join(OsString::from_vec(b"images-\x82".to_vec()));
    let invalid_output_plan = command()
        .env_remove("OPENAI_API_KEY")
        .args([
            "run",
            "plan",
            "--manifest",
            manifest.to_str().unwrap(),
            "--mode",
            "direct",
            "--parallelism",
            "1",
            "--max-assets",
            "1",
            "--json",
        ])
        .arg("--output-dir")
        .arg(&invalid_output)
        .output()
        .unwrap();
    assert_eq!(invalid_output_plan.status.code(), Some(3));
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid_output_plan.stdout).unwrap()["error"]["code"],
        "unsafe_output_directory"
    );
}
