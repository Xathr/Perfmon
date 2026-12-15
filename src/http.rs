//! A small HTTP GET over `wasi:http` (0.3), for the update check. Pumpkin only lets the request
//! out when the plugin has the `http.outbound` permission.

use crate::update::{Url, parse_url, redirect_target};
use wasip3::http::client;
use wasip3::http::types::{ErrorCode, Fields, Method, Request, RequestOptions, Response, Scheme};
use wasip3::wit_bindgen::StreamResult;

const USER_AGENT: &str = concat!("perfmon/", env!("CARGO_PKG_VERSION"), " (Pumpkin plugin)");
const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT_NS: u64 = 4_000_000_000;
const FIRST_BYTE_TIMEOUT_NS: u64 = 6_000_000_000;
const BETWEEN_BYTES_TIMEOUT_NS: u64 = 6_000_000_000;

enum Reply {
    Body(Vec<u8>),
    Redirect(String),
}

/// Fetches `url`, following redirects, and returns the body. Fails on any status but 200 and on
/// a body longer than `max_bytes`.
pub async fn get(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        match fetch(&parse_url(&url)?, max_bytes).await? {
            Reply::Body(body) => return Ok(body),
            Reply::Redirect(next) => url = next,
        }
    }
    Err("too many redirects".into())
}

async fn fetch(url: &Url, max_bytes: usize) -> Result<Reply, String> {
    let list: Vec<(String, Vec<u8>)> = [("user-agent", USER_AGENT), ("accept", "application/json, application/wasm, */*")].iter().map(|(n, v)| ((*n).to_string(), v.as_bytes().to_vec())).collect();
    let headers = Fields::from_list(&list).map_err(|e| format!("headers: {e:?}"))?;
    let options = RequestOptions::new();
    let _ = options.set_connect_timeout(Some(CONNECT_TIMEOUT_NS));
    let _ = options.set_first_byte_timeout(Some(FIRST_BYTE_TIMEOUT_NS));
    let _ = options.set_between_bytes_timeout(Some(BETWEEN_BYTES_TIMEOUT_NS));
    let (_trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
    let (request, _sent) = Request::new(headers, None, trailers_rx, Some(options));
    let bad = |()| "could not build the request".to_string();
    request.set_method(&Method::Get).map_err(bad)?;
    request.set_scheme(Some(&if url.https { Scheme::Https } else { Scheme::Http })).map_err(bad)?;
    request.set_authority(Some(&url.authority)).map_err(bad)?;
    request.set_path_with_query(Some(&url.path)).map_err(bad)?;

    let explain = |e: ErrorCode| match e {
        ErrorCode::HttpRequestDenied => "the http.outbound permission is not granted".to_string(),
        e => format!("{} ({e:?})", url.authority),
    };
    let response = client::send(request).await.map_err(explain)?;
    let status = response.get_status_code();
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        let location = response.get_headers().get("location").into_iter().next().ok_or(format!("HTTP {status} without a Location header"))?;
        return redirect_target(url, &String::from_utf8_lossy(&location)).map(Reply::Redirect);
    }
    let (_done_tx, done_rx) = wasip3::wit_future::new(|| Ok(()));
    let (mut stream, _trailers) = Response::consume_body(response, done_rx);
    let mut body = Vec::new();
    let mut buf = Vec::with_capacity(64 * 1024);
    loop {
        let (result, got) = stream.read(buf).await;
        buf = got;
        match result {
            StreamResult::Complete(_) => {
                body.extend_from_slice(&buf);
                buf.clear();
                if body.len() > max_bytes {
                    return Err(format!("reply from {} is larger than {max_bytes} bytes", url.authority));
                }
            }
            _ => break,
        }
    }
    if status != 200 {
        // The Market explains errors in a short line of text, such as "Plugin not found on Pumpkin Market".
        let why = std::str::from_utf8(&body).ok().map(str::trim).filter(|t| !t.is_empty() && t.len() < 200 && !t.contains('<')).map(str::to_string);
        return Err(match why {
            Some(why) => format!("HTTP {status} from {}: {why}", url.authority),
            None => format!("HTTP {status} from {}", url.authority),
        });
    }
    Ok(Reply::Body(body))
}
