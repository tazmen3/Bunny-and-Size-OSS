use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;
use crate::CancellationToken;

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

const EMPTY: &str = r#"{ "entries": [], "cursor": "", "has_more": false }"#;
const TOKEN_A: &str =
    r#"{ "access_token": "access_a", "expires_in": 14400, "token_type": "bearer" }"#;
const TOKEN_B: &str = r#"{ "access_token": "access_b", "refresh_token": "refresh_b", "expires_in": 14400, "token_type": "bearer" }"#;
const SHORT_TOKEN: &str =
    r#"{ "access_token": "access_a", "expires_in": 30, "token_type": "bearer" }"#;

fn limited(headers: &'static str) -> Reply {
    Reply {
        headers,
        ..Reply::new(429, "")
    }
}

fn session(
    tokens: Vec<Reply>,
    pages: Vec<Reply>,
    cancel: CancellationToken,
) -> (
    DropboxSession,
    JoinHandle<Vec<Request>>,
    JoinHandle<Vec<Request>>,
) {
    let (oauth, grants) = server(tokens);
    let (api, listings) = server(pages);
    let oauth = DropboxOAuth::with_transport("app_key", oauth).unwrap();
    let mut session =
        DropboxSession::with_transport(oauth, "refresh_a", cancel, Arc::default(), api).unwrap();
    session.set_second(Duration::from_millis(1));
    (session, grants, listings)
}

#[test]
fn typed_folders_become_dropbox_paths() {
    for whole in ["", "/", "  ", " // "] {
        assert_eq!(folder_path(whole), ROOT_FOLDER);
    }
    for photos in ["Photos/Été", "/Photos/Été", " /Photos/Été/ "] {
        assert_eq!(folder_path(photos), "/Photos/Été");
    }
}

#[test]
fn a_scan_waits_when_asked_and_survives_a_short_outage() {
    let (mut session, _, listings) = session(
        vec![Reply::new(200, TOKEN_A)],
        vec![
            limited("Retry-After: 6\r\n"),
            limited(""),
            Reply::new(503, "{}"),
            Reply::new(200, EMPTY),
        ],
        CancellationToken::default(),
    );
    let waiting = session.waiting.clone();
    assert!(session.list("", None).unwrap().entries.is_empty());
    assert!(!waiting.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(listings.join().unwrap().len(), 4);
}

#[test]
fn waits_and_retries_stay_bounded() {
    let pages = [limited("Retry-After: 301\r\n")]
        .into_iter()
        .chain((0..6).map(|_| limited("Retry-After: 0\r\n")))
        .chain((0..4).map(|_| Reply::new(503, "{}")))
        .chain([Reply::new(403, "")])
        .collect();
    let (mut session, _, listings) = session(
        vec![Reply::new(200, TOKEN_A)],
        pages,
        CancellationToken::default(),
    );
    for seconds in [301, 0] {
        assert!(matches!(
            session.list("", None),
            Err(RemoteError::RateLimited { retry_after_seconds: Some(value) }) if value == seconds
        ));
    }
    assert!(matches!(
        session.list("", None),
        Err(RemoteError::Unavailable)
    ));
    // A refusal is final: asking again would not change it.
    assert!(matches!(
        session.list("", None),
        Err(RemoteError::AccessDenied)
    ));
    assert_eq!(listings.join().unwrap().len(), 12);
}

#[test]
fn an_expired_token_is_renewed_without_losing_the_listing() {
    // First an early refusal, then an announced expiry inside the margin.
    let refused = r#"{ "error": { ".tag": "expired_access_token" } }"#;
    let (mut early, grants, listings) = session(
        vec![Reply::new(200, TOKEN_A), Reply::new(200, TOKEN_B)],
        vec![Reply::new(401, refused), Reply::new(200, EMPTY)],
        CancellationToken::default(),
    );
    assert!(early.rotated_refresh_token().is_none());
    early.list("", None).unwrap();
    assert_eq!(early.rotated_refresh_token(), Some("refresh_b"));
    assert_eq!(grants.join().unwrap().len(), 2);
    let sent = listings.join().unwrap();
    assert_eq!(sent[0].authorization.as_deref(), Some("Bearer access_a"));
    assert_eq!(sent[1].authorization.as_deref(), Some("Bearer access_b"));

    let (mut due, grants, listings) = session(
        vec![Reply::new(200, SHORT_TOKEN), Reply::new(200, TOKEN_B)],
        vec![Reply::new(200, EMPTY)],
        CancellationToken::default(),
    );
    due.list("", None).unwrap();
    assert_eq!(grants.join().unwrap().len(), 2);
    let sent = listings.join().unwrap();
    assert_eq!(sent[0].authorization.as_deref(), Some("Bearer access_b"));
}

#[test]
fn a_revoked_grant_stops_after_one_renewal() {
    let (mut session, grants, listings) = session(
        vec![
            Reply::new(200, TOKEN_A),
            Reply::new(400, r#"{ "error": "invalid_grant" }"#),
        ],
        vec![Reply::new(401, "{}")],
        CancellationToken::default(),
    );
    assert!(matches!(
        session.list("", None),
        Err(RemoteError::Authentication)
    ));
    assert_eq!(grants.join().unwrap().len(), 2);
    assert_eq!(listings.join().unwrap().len(), 1);
}

#[test]
fn cancelling_does_not_wait_for_the_delay() {
    let cancel = CancellationToken::default();
    let (mut session, _, listings) = session(
        vec![Reply::new(200, TOKEN_A)],
        vec![limited("Retry-After: 300\r\n")],
        cancel.clone(),
    );
    session.set_second(Duration::from_secs(1));
    let waiting = session.waiting.clone();
    let started = Instant::now();
    let stop = thread::spawn(move || {
        while !waiting.load(std::sync::atomic::Ordering::Relaxed) {
            assert!(started.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(2));
        }
        cancel.cancel();
    });
    assert!(matches!(
        session.list("", None),
        Err(RemoteError::Cancelled)
    ));
    stop.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(listings.join().unwrap().len(), 1);
}

#[test]
fn a_whole_tree_is_asked_once_and_placed_below_the_typed_folder() {
    let (mut session, _, listings) = session(
        vec![Reply::new(200, TOKEN_A)],
        vec![
            Reply::new(
                200,
                r#"{"entries":[
                    {".tag":"folder","id":"id:root","name":"Été","path_lower":"/photos/été"},
                    {".tag":"folder","id":"id:a","name":"A","path_lower":"/photos/été/a",
                     "sharing_info":{"read_only":true,"traverse_only":true,"no_access":false}},
                    {".tag":"file","id":"id:f","name":"F.jpg","path_lower":"/photos/été/a/f.jpg","size":12}
                ],"cursor":"opaque_tree","has_more":true}"#,
            ),
            limited("Retry-After: 0\r\n"),
            Reply::new(
                200,
                r#"{"entries":[
                    {".tag":"deleted","name":"F.jpg","path_lower":"/photos/été/a/f.jpg"},
                    {".tag":"folder","id":"id:b","name":"B","path_lower":"/photos/été/b",
                     "sharing_info":{"read_only":false}}
                ],"cursor":"end","has_more":false}"#,
            ),
        ],
        CancellationToken::default(),
    );
    let first = session.tree("/Photos/Été", None).unwrap().unwrap();
    assert_eq!(first.next.as_deref(), Some("opaque_tree"));
    let entry = |path: &str, id: &str, name: &str, kind| TreeEntry {
        path: path.into(),
        item: Some(RemoteEntry {
            id: id.into(),
            name: name.into(),
            kind,
        }),
        unread: false,
    };
    let picture = RemoteKind::File {
        logical_bytes: Some(12),
    };
    assert_eq!(
        first.entries,
        [
            TreeEntry {
                unread: true,
                ..entry("/a", "id:a", "A", RemoteKind::Directory)
            },
            entry("/a/f.jpg", "id:f", "F.jpg", picture),
        ]
    );
    let last = session
        .tree("/Photos/Été", first.next.as_deref())
        .unwrap()
        .unwrap();
    assert!(last.next.is_none());
    assert_eq!(
        last.entries,
        [
            TreeEntry {
                path: "/a/f.jpg".into(),
                item: None,
                unread: false,
            },
            entry("/b", "id:b", "B", RemoteKind::Directory),
        ]
    );
    let sent = listings.join().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&sent[0].body).unwrap(),
        json!({
            "path": "/Photos/Été",
            "recursive": true,
            "include_deleted": false,
            "include_non_downloadable_files": true,
            "limit": 2000
        })
    );
    assert_eq!(sent[2].path, CONTINUE_LIST);
}

#[test]
fn a_tree_entry_without_a_usable_place_is_refused() {
    for body in [
        r#"{"entries":[{".tag":"file","id":"id:f","name":"f","size":1}],"cursor":"end","has_more":false}"#,
        r#"{"entries":[{".tag":"file","id":"id:f","name":"f","size":1,"path_lower":"/photos2/f"}],"cursor":"end","has_more":false}"#,
        r#"{"entries":[{".tag":"file","name":"f","size":1,"path_lower":"/photos/f"}],"cursor":"end","has_more":false}"#,
    ] {
        let (api, listings) = server(vec![Reply::new(200, body)]);
        let mut client = DropboxClient::with_transport("access_a", api).unwrap();
        assert!(matches!(
            client.tree("/Photos", None),
            Some(Err(RemoteError::InvalidResponse))
        ));
        listings.join().unwrap();
    }
}
