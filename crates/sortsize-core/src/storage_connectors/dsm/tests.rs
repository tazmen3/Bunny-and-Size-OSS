use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    thread::{self, JoinHandle},
};

const APIS: &str = r#"{"data":{"SYNO.API.Auth":{"maxVersion":7,"minVersion":1,"path":"entry.cgi"},"SYNO.FileStation.List":{"maxVersion":2,"minVersion":1,"path":"entry.cgi","requestFormat":"JSON"}},"success":true}"#;
const SIGNED_IN: &str = r#"{"data":{"did":"device-token","sid":"test-sid"},"success":true}"#;
const DONE: &str = r#"{"success":true}"#;

/// Answers one connection per reply and returns the requests with their bodies.
fn serve(replies: Vec<String>) -> (Endpoint, JoinHandle<Vec<String>>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint =
        Endpoint::with_scheme(&server.local_addr().unwrap().to_string(), "http").unwrap();
    let task = thread::spawn(move || {
        replies
            .into_iter()
            .map(|reply| {
                let (mut stream, _) = server.accept().unwrap();
                let request = request(&stream);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
                request
            })
            .collect()
    });
    (endpoint, task)
}

fn request(stream: &TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut text = String::new();
    let mut length = 0;
    loop {
        let start = text.len();
        reader.read_line(&mut text).unwrap();
        let line = text[start..].to_ascii_lowercase();
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    text + &String::from_utf8(body).unwrap()
}

fn login<'a>() -> Login<'a> {
    Login {
        user: "tester",
        password: "p&ss=é",
        code: None,
        device: None,
        remember_device: false,
        certificate: None,
    }
}

fn open(endpoint: &Endpoint, login: &Login<'_>) -> Result<DsmClient, ConnectError> {
    DsmClient::open(tls::plain_agent(), endpoint, login)
}

fn failure(code: i64) -> String {
    format!(r#"{{"error":{{"code":{code},"errors":{{"types":[]}}}},"success":false}}"#)
}

#[test]
fn addresses_require_https_and_never_carry_credentials() {
    for (text, expected) in [
        ("192.0.2.4", "https://192.0.2.4:5001"),
        (" NAS ", "https://nas:5001"),
        ("nas:5443", "https://nas:5443"),
        ("https://nas.example/", "https://nas.example"),
        ("https://[2001:db8::1]:5001", "https://[2001:db8::1]:5001"),
    ] {
        assert_eq!(Endpoint::parse(text).unwrap().as_str(), expected);
    }
    assert_eq!(
        Endpoint::parse("http://192.0.2.4:5000/"),
        Err(ConnectError::HttpsRequired)
    );
    for text in [
        "",
        "https://",
        "https://user:pass@nas",
        "https://nas/path",
        "https://nas/?sid=x",
        "https://nas:bad",
        "nas/share",
    ] {
        assert_eq!(Endpoint::parse(text), Err(ConnectError::Address), "{text}");
    }
    assert_eq!(folder_path(" / ").unwrap(), ALL_SHARES);
    assert_eq!(folder_path("photo/été 2026/").unwrap(), "/photo/été 2026");
    for path in ["photo/../homes", "photo//x", "./photo"] {
        assert!(folder_path(path).is_err(), "{path}");
    }
}

#[test]
fn fingerprints_round_trip() {
    let fingerprint = Fingerprint::of(b"certificate");
    let text = fingerprint.to_string();
    assert_eq!(text.len(), 95);
    assert_eq!(Fingerprint::parse(&text), Some(fingerprint));
    for bad in [
        "",
        &text[3..],
        &format!("{text}:00"),
        &text.replace(':', ""),
    ] {
        assert_eq!(Fingerprint::parse(bad), None);
    }
}

#[test]
fn signs_in_lists_pages_and_signs_out() {
    let shares = r#"{"data":{"offset":0,"total":2,"shares":[
        {"isdir":true,"name":"photo","path":"/photo"},
        {"isdir":true,"name":"locked","path":"/locked"}]},"success":true}"#;
    let first = r#"{"data":{"offset":0,"total":4,"files":[
        {"isdir":true,"name":"été & co","path":"/photo/été & co"},
        {"isdir":false,"name":"a","path":"/photo/a","additional":{"size":19}},
        {"isdir":false,"name":"b","path":"/photo/b"}]},"success":true}"#;
    let last = r#"{"data":{"offset":3,"total":4,"files":[
        {"isdir":true,"name":"escape","path":"/homes/other"}]},"success":true}"#;
    let (endpoint, server) = serve(
        [
            APIS,
            SIGNED_IN,
            shares,
            first,
            last,
            &failure(407),
            &failure(119),
            DONE,
        ]
        .map(str::to_owned)
        .into(),
    );
    let mut client = open(&endpoint, &login()).unwrap();
    assert!(client.device().is_none(), "token kept without consent");
    let page = client.list(ALL_SHARES, None).unwrap();
    assert!(page.next.is_none());
    assert_eq!(page.entries[0].id, "/photo");
    assert_eq!(page.entries[0].kind, RemoteKind::Directory);

    let page = client.list("/photo", None).unwrap();
    let kinds: Vec<_> = page.entries.iter().map(|entry| entry.kind).collect();
    assert_eq!(
        kinds,
        [
            RemoteKind::Directory,
            RemoteKind::File {
                logical_bytes: Some(19)
            },
            RemoteKind::File {
                logical_bytes: None
            },
        ]
    );
    let page = client.list("/photo", page.next.as_deref()).unwrap();
    assert_eq!(page.entries[0].kind, RemoteKind::Unavailable);
    assert!(page.next.is_none());
    assert_eq!(
        client.list("/locked", None).err(),
        Some(RemoteError::AccessDenied)
    );
    assert_eq!(
        client.list("/photo/été & co", None).err(),
        Some(RemoteError::Authentication)
    );
    drop(client);

    let requests = server.join().unwrap();
    let lines: Vec<_> = requests.iter().map(|r| r.lines().next().unwrap()).collect();
    assert!(lines[0].starts_with("GET /webapi/query.cgi?"));
    assert!(lines[1].starts_with("POST /webapi/entry.cgi HTTP"));
    assert!(requests[1].contains("passwd=p%26ss%3D%C3%A9"));
    assert!(!requests[1].contains("enable_device_token"));
    assert!(lines[2].contains("method=list_share"));
    assert!(lines[4].contains("offset=3"));
    assert!(
        lines[6].contains("folder_path=%22%2Fphoto%2F%C3%A9t%C3%A9%20%26%20co%22")
            || lines[6].contains("folder_path=%22/photo/%C3%A9t%C3%A9%20%26%20co%22"),
        "{}",
        lines[6]
    );
    assert!(lines[7].contains("method=logout"));
    for (index, request) in requests.iter().enumerate() {
        let lower = request.to_ascii_lowercase();
        assert_eq!(lower.contains("cookie: id=test-sid"), index >= 2);
        assert!(!lines[index].contains("test-sid") && !lines[index].contains("passwd"));
    }
}

#[test]
fn a_code_is_sent_once_and_can_return_a_device_token() {
    let (endpoint, server) = serve(
        [APIS, SIGNED_IN, DONE, APIS, SIGNED_IN, DONE]
            .map(str::to_owned)
            .into(),
    );
    let client = open(
        &endpoint,
        &Login {
            code: Some("123456"),
            device: Some("old"),
            remember_device: true,
            ..login()
        },
    )
    .unwrap();
    assert_eq!(client.device().unwrap().expose(), "device-token");
    drop(client);
    drop(
        open(
            &endpoint,
            &Login {
                device: Some("device-token"),
                ..login()
            },
        )
        .unwrap(),
    );
    let requests = server.join().unwrap();
    assert!(requests[1].contains("otp_code=123456") && !requests[1].contains("device_id"));
    assert!(requests[1].contains("enable_device_token=yes"));
    assert!(requests[4].contains("device_id=device-token") && !requests[4].contains("otp_code"));
}

#[test]
fn sign_in_failures_stay_distinct_and_are_never_retried() {
    for (code, expected) in [
        (400, ConnectError::Credentials),
        (401, ConnectError::AccountDisabled),
        (402, ConnectError::PermissionDenied),
        (403, ConnectError::CodeRequired),
        (404, ConnectError::CodeRejected),
        (406, ConnectError::CodeSetupRequired),
        (407, ConnectError::AddressBlocked),
        (409, ConnectError::PasswordExpired),
        (100, ConnectError::Source(RemoteError::InvalidResponse)),
    ] {
        let (endpoint, server) = serve(vec![APIS.into(), failure(code)]);
        assert_eq!(open(&endpoint, &login()).err(), Some(expected));
        assert_eq!(server.join().unwrap().len(), 2);
    }
}

#[test]
fn unsupported_or_unsafe_discovery_never_receives_the_password() {
    for reply in [
        failure(102),
        r#"{"data":{},"success":true}"#.into(),
        APIS.replace("\"maxVersion\":2", "\"maxVersion\":1"),
        APIS.replace("entry.cgi", "../entry.cgi"),
        APIS.replace("entry.cgi", "//other.test/x"),
        "<html></html>".into(),
    ] {
        let (endpoint, server) = serve(vec![reply]);
        assert!(open(&endpoint, &login()).is_err());
        assert!(!server.join().unwrap()[0].contains("passwd"));
    }
}

#[test]
fn incoherent_listings_never_look_complete() {
    let empty = r#"{"data":{"offset":0,"total":3,"files":[]},"success":true}"#;
    let shifted = r#"{"data":{"offset":5,"total":0,"files":[]},"success":true}"#;
    let hostile = r#"{"data":{"sid":"a; Path=/"},"success":true}"#;
    let (endpoint, server) = serve(
        [APIS, SIGNED_IN, empty, shifted, DONE, APIS, hostile]
            .map(str::to_owned)
            .into(),
    );
    let mut client = open(&endpoint, &login()).unwrap();
    for _ in 0..2 {
        assert_eq!(
            client.list("/photo", None).err(),
            Some(RemoteError::InvalidResponse)
        );
    }
    // Refused locally, without any request.
    let deep = "/x".repeat(MAX_DEPTH + 1);
    for folder in ["photo", "/photo/../homes", "/photo//x", &deep] {
        assert!(client.list(folder, None).is_err(), "{folder}");
    }
    drop(client);
    assert_eq!(
        open(&endpoint, &login()).err(),
        Some(ConnectError::Source(RemoteError::InvalidResponse))
    );
    server.join().unwrap();
}

#[test]
fn the_personal_folder_is_only_skipped_when_homes_really_covers_it() {
    let shares = r#"{"data":{"offset":0,"total":3,"shares":[
        {"isdir":true,"name":"home","path":"/home"},
        {"isdir":true,"name":"homes","path":"/homes"},
        {"isdir":true,"name":"photo","path":"/photo"}]},"success":true}"#;
    let alone = r#"{"data":{"offset":0,"total":1,"shares":[
        {"isdir":true,"name":"home","path":"/home"}]},"success":true}"#;
    let homes = |name: &str| {
        format!(
            r#"{{"data":{{"offset":0,"total":1,"files":[
            {{"isdir":true,"name":"{name}","path":"/homes/{name}"}}]}},"success":true}}"#
        )
    };
    let empty = r#"{"data":{"offset":0,"total":0,"files":[]},"success":true}"#;
    let all = ["/home", "/homes", "/photo"];
    for (replies, expected) in [
        // Read in both places, whatever the letter case used at sign-in.
        (
            vec![shares.into(), homes("Tester"), empty.into()],
            &all[1..],
        ),
        // Another account, or a folder that `/homes` does not let us read.
        (vec![shares.into(), homes("tester2")], &all[..]),
        (vec![shares.into(), homes("tester"), failure(407)], &all[..]),
        (vec![shares.into(), failure(407)], &all[..]),
        (vec![alone.into()], &all[..1]),
    ] {
        let sent = replies.len();
        let replies = [
            vec![APIS.into(), SIGNED_IN.into()],
            replies,
            vec![DONE.into()],
        ]
        .concat();
        let (endpoint, server) = serve(replies);
        let mut client = open(&endpoint, &login()).unwrap();
        let page = client.list(ALL_SHARES, None).unwrap();
        let paths: Vec<_> = page.entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(paths, expected);
        assert!(page.next.is_none());
        drop(client);
        assert_eq!(server.join().unwrap().len(), sent + 3);
    }

    // A lost session is reported instead of silently counting twice.
    let (endpoint, server) = serve(vec![
        APIS.into(),
        SIGNED_IN.into(),
        shares.into(),
        failure(119),
        DONE.into(),
    ]);
    let mut client = open(&endpoint, &login()).unwrap();
    assert_eq!(
        client.list(ALL_SHARES, None).err(),
        Some(RemoteError::Authentication)
    );
    drop(client);
    server.join().unwrap();
}

/// Contacts a NAS chosen by the tester, with a wrong fingerprint and no account.
#[test]
#[ignore = "requires BUNNY_DSM_TEST_ENDPOINT, a NAS on the local network"]
fn live_certificate_is_checked_before_any_credential() {
    let endpoint = Endpoint::parse(&std::env::var("BUNNY_DSM_TEST_ENDPOINT").unwrap()).unwrap();
    let unknown = DsmClient::connect(&endpoint, &login()).err().unwrap();
    let ConnectError::Certificate {
        fingerprint,
        changed: false,
    } = unknown
    else {
        panic!("{unknown:?}");
    };
    println!("{fingerprint}");
    let other = Login {
        certificate: Some(Fingerprint::of(b"other")),
        ..login()
    };
    assert_eq!(
        DsmClient::connect(&endpoint, &other).err(),
        Some(ConnectError::Certificate {
            fingerprint,
            changed: true
        })
    );
    // The confirmed certificate opens a verified channel. Stop at discovery.
    let agent = tls::agent(Some(fingerprint), Arc::default()).unwrap();
    let apis: Result<Apis, _> = get(
        &agent,
        &endpoint,
        "query.cgi",
        &[
            ("api", "SYNO.API.Info"),
            ("version", "1"),
            ("method", "query"),
            ("query", "SYNO.API.Auth,SYNO.FileStation.List"),
        ],
        None,
    );
    let apis = apis.ok().unwrap();
    assert!(supported(apis.auth, 6).is_ok() && supported(apis.list, 2).is_ok());
}
