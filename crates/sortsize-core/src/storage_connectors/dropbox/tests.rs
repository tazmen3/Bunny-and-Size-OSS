use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;

struct Request {
    path: String,
    authorization: Option<String>,
    content_type: Option<String>,
    body: String,
}

struct Reply {
    status: u16,
    headers: &'static str,
    declared_len: Option<usize>,
    body: &'static str,
}

impl Reply {
    fn new(status: u16, body: &'static str) -> Self {
        Self {
            status,
            headers: "",
            declared_len: None,
            body,
        }
    }
}

fn server(replies: Vec<Reply>) -> (Transport, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let transport =
        Transport::with_origin(format!("http://{}", listener.local_addr().unwrap()), false);
    listener.set_nonblocking(true).unwrap();
    let received = thread::spawn(move || {
        replies
            .into_iter()
            .map(|reply| {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("missing mock HTTP request: {error}"),
                    }
                };
                // Winsock inherits the listener's nonblocking mode. Only
                // accept() is polled here; reads below use the socket timeout.
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut start = String::new();
                reader.read_line(&mut start).unwrap();
                let mut start = start.split_whitespace();
                assert_eq!(start.next(), Some("POST"));
                let path = start.next().unwrap().to_owned();

                let mut authorization = None;
                let mut content_type = None;
                let mut body_len = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    let value = value.trim();
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => authorization = Some(value.to_owned()),
                        "content-type" => content_type = Some(value.to_owned()),
                        "content-length" => body_len = value.parse().unwrap(),
                        _ => {}
                    }
                }
                let mut body = vec![0; body_len];
                std::io::Read::read_exact(&mut reader, &mut body).unwrap();
                let body = String::from_utf8(body).unwrap();

                write!(
                    stream,
                    "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
                    reply.status,
                    reply.declared_len.unwrap_or(reply.body.len()),
                    reply.headers,
                    reply.body
                ).unwrap();
                Request { path, authorization, content_type, body }
            })
            .collect()
    });
    (transport, received)
}

#[test]
fn lists_one_folder_at_a_time_and_keeps_cursors_and_ids_opaque() {
    let (transport, received) = server(vec![
        Reply::new(
            200,
            r#"{ "entries": [
                { ".tag": "folder", "id": "id:folder+_1", "name": "Données" },
                { ".tag": "file", "id": "id:zero", "name": "vide", "size": 0 },
                { ".tag": "file", "id": "id:unknown", "name": "inconnu" }
            ], "cursor": "opaque+/_cursor", "has_more": true }"#,
        ),
        Reply::new(
            200,
            r#"{ "entries": [{
                ".tag": "file", "id": "id:b", "name": "actif", "size": 18446744073709551615
            }], "cursor": "ignored", "has_more": false }"#,
        ),
        Reply::new(
            200,
            r#"{ "entries": [], "cursor": "empty-folder", "has_more": false }"#,
        ),
    ]);
    let mut client = DropboxClient::with_transport("test_access", transport).unwrap();
    let first = client.list(ROOT_FOLDER, None).unwrap();
    assert_eq!(first.entries[0].name, "Données");
    assert_eq!(first.entries[0].id, "id:folder+_1");
    assert!(matches!(first.entries[0].kind, RemoteKind::Directory));
    assert!(matches!(
        first.entries[1].kind,
        RemoteKind::File {
            logical_bytes: Some(0)
        }
    ));
    assert!(matches!(
        first.entries[2].kind,
        RemoteKind::File {
            logical_bytes: None
        }
    ));
    assert_eq!(first.next.as_deref(), Some("opaque+/_cursor"));

    let second = client.list(ROOT_FOLDER, first.next.as_deref()).unwrap();
    assert!(second.next.is_none());
    assert!(matches!(
        second.entries[0].kind,
        RemoteKind::File {
            logical_bytes: Some(u64::MAX)
        }
    ));
    assert!(
        client
            .list(&first.entries[0].id, None)
            .unwrap()
            .entries
            .is_empty()
    );

    let requests = received.join().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| request.authorization.as_deref() == Some("Bearer test_access"))
    );
    let payload: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(requests[0].path, LIST_FOLDER);
    assert_eq!(
        payload,
        json!({
            "path": "",
            "recursive": false,
            "include_deleted": false,
            "include_non_downloadable_files": true,
            "limit": 500
        })
    );
    assert_eq!(requests[1].path, CONTINUE_LIST);
    assert_eq!(
        serde_json::from_str::<Value>(&requests[1].body).unwrap(),
        json!({"cursor":"opaque+/_cursor"})
    );
    assert_eq!(requests[2].path, LIST_FOLDER);
    assert_eq!(
        serde_json::from_str::<Value>(&requests[2].body).unwrap()["path"],
        "id:folder+_1"
    );
}

#[test]
fn reports_provider_access_failures_and_does_not_follow_redirects() {
    let (transport, received) = server(vec![
        Reply::new(401, r#"{ "error": { ".tag": "expired_access_token" } }"#),
        Reply::new(401, r#"{ "error": { ".tag": "missing_scope" } }"#),
        Reply::new(403, ""),
        Reply::new(
            409,
            r#"{ "error": { ".tag": "path", "path": { ".tag": "restricted_content" } } }"#,
        ),
        Reply::new(
            409,
            r#"{ "error": { ".tag": "path", "path": { ".tag": "not_found" } } }"#,
        ),
        Reply::new(409, r#"{ "error": { ".tag": "reset" } }"#),
        Reply {
            status: 429,
            headers: "Retry-After: 6\r\n",
            declared_len: None,
            body: "",
        },
        Reply::new(429, r#"{ "error": { "retry_after": 15 } }"#),
        Reply::new(503, "{}"),
        Reply {
            status: 302,
            headers: "Location: https://unrelated.invalid/\r\n",
            declared_len: None,
            body: "",
        },
        Reply::new(200, r#"{ "entries": [], "cursor": "", "has_more": true }"#),
    ]);
    let mut client = DropboxClient::with_transport("test_access", transport).unwrap();
    assert!(matches!(
        client.list("", None),
        Err(RemoteError::Authentication)
    ));
    for _ in 0..3 {
        assert!(matches!(
            client.list("", None),
            Err(RemoteError::AccessDenied)
        ));
    }
    assert!(matches!(client.list("", None), Err(RemoteError::NotFound)));
    assert!(matches!(
        client.list("", Some("resettable-cursor")),
        Err(RemoteError::Unavailable)
    ));
    for seconds in [6, 15] {
        assert!(matches!(
            client.list("", None),
            Err(RemoteError::RateLimited { retry_after_seconds: Some(value) }) if value == seconds
        ));
    }
    assert!(matches!(
        client.list("", None),
        Err(RemoteError::Unavailable)
    ));
    for _ in 0..2 {
        assert!(matches!(
            client.list("", None),
            Err(RemoteError::InvalidResponse)
        ));
    }
    assert_eq!(received.join().unwrap().len(), 11);
}

#[test]
fn distinguishes_network_cut_from_oversized_listing() {
    let (transport, received) = server(vec![
        Reply {
            declared_len: Some(200),
            ..Reply::new(200, "{")
        },
        Reply {
            declared_len: Some(PAGE_BODY_BYTES as usize + 1),
            ..Reply::new(200, "")
        },
    ]);
    let mut client = DropboxClient::with_transport("test_access", transport).unwrap();
    assert!(matches!(
        client.list("", None),
        Err(RemoteError::Unavailable)
    ));
    assert!(matches!(
        client.list("", None),
        Err(RemoteError::InvalidResponse)
    ));
    assert_eq!(received.join().unwrap().len(), 2);
}

#[test]
fn pkce_authorizes_refreshes_and_revokes_only_the_current_grant() {
    let (oauth_transport, auth_requests) = server(vec![
        Reply::new(
            200,
            r#"{ "access_token": "access_a", "refresh_token": "refresh_a", "account_id": "dbid:a", "expires_in": 14400, "token_type": "bearer" }"#,
        ),
        Reply::new(
            200,
            r#"{ "access_token": "access_b", "expires_in": 14400, "token_type": "bearer" }"#,
        ),
        Reply::new(400, r#"{ "error": "invalid_grant" }"#),
    ]);
    let (api_transport, api_requests) = server(vec![Reply::new(200, "null")]);
    let oauth = DropboxOAuth::with_transport("app_key", oauth_transport).unwrap();
    let consent = oauth.begin().unwrap();
    let url = consent.url().to_owned();
    assert!(url.starts_with("https://www.dropbox.com/oauth2/authorize?client_id=app_key&"));
    assert!(url.contains("&scope=files.metadata.read&"));
    assert!(url.contains("&token_access_type=offline&"));
    assert!(url.contains("&code_challenge_method=S256&"));
    assert!(!url.contains("redirect_uri"));
    assert_ne!(url, oauth.begin().unwrap().url());

    let tokens = oauth.exchange(consent, "  pasted+code  ").unwrap();
    assert_eq!(tokens.access_token(), "access_a");
    assert_eq!(tokens.refresh_token(), Some("refresh_a"));
    assert_eq!(tokens.account_id(), Some("dbid:a"));
    assert_eq!(tokens.expires_in(), 14400);
    let renewed = oauth.refresh(tokens.refresh_token().unwrap()).unwrap();
    assert_eq!(renewed.access_token(), "access_b");
    assert!(renewed.refresh_token().is_none());
    assert!(matches!(
        oauth.refresh("revoked"),
        Err(RemoteError::Authentication)
    ));

    let client = DropboxClient::with_transport(renewed.access_token(), api_transport).unwrap();
    client.revoke().unwrap();

    let oauth_requests = auth_requests.join().unwrap();
    assert!(oauth_requests.iter().all(|request| {
        request.path == "/oauth2/token"
            && request.authorization.is_none()
            && request.content_type.as_deref() == Some("application/x-www-form-urlencoded")
    }));
    let exchange = &oauth_requests[0].body;
    assert!(exchange.contains("grant_type=authorization_code"));
    assert!(exchange.contains("&code=pasted%2Bcode&"));
    assert!(!exchange.contains("client_secret"));
    let verifier = exchange.split("&code_verifier=").nth(1).unwrap();
    assert_eq!(verifier.len(), 43);
    assert!(url.ends_with(&format!(
        "={}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
    )));
    assert_eq!(
        oauth_requests[1].body,
        "grant_type=refresh_token&client_id=app_key&refresh_token=refresh_a"
    );

    let mut api_requests = api_requests.join().unwrap();
    let request = api_requests.pop().unwrap();
    assert_eq!(request.path, REVOKE);
    assert_eq!(request.authorization.as_deref(), Some("Bearer access_b"));
    assert_eq!(request.content_type.as_deref(), Some("application/json"));
    assert_eq!(request.body, "null");
}

#[test]
fn rejects_malformed_credentials_before_network_access() {
    assert!(matches!(
        DropboxOAuth::new("x&scope=write"),
        Err(RemoteError::Authentication)
    ));
    assert!(matches!(
        DropboxClient::new("test\r\nInjected: invalid"),
        Err(RemoteError::Authentication)
    ));
    let oauth = DropboxOAuth::new("test-app-key").unwrap();
    let other = DropboxOAuth::new("other-app-key").unwrap();
    let consent = oauth.begin().unwrap();
    assert!(matches!(
        other.exchange(consent, "code"),
        Err(RemoteError::Authentication)
    ));
    assert!(matches!(
        oauth.refresh(""),
        Err(RemoteError::Authentication)
    ));
}
