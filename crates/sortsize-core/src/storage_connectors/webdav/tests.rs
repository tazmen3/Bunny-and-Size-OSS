use super::*;
use crate::storage_connectors::RemoteKind;
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    thread,
};

const COLLECTION: &str = "<d:resourcetype><d:collection/></d:resourcetype>";

fn resource(path: &str, properties: &str) -> String {
    format!(
        "<d:response><d:href>{path}</d:href><d:propstat><d:prop>{properties}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

fn listing(folder: &str, children: &str) -> String {
    format!(
        "<d:multistatus xmlns:d='DAV:'>{}{children}</d:multistatus>",
        resource(folder, COLLECTION)
    )
}

fn client() -> WebDavClient {
    WebDavClient::new("https://example.test/dav/", "", "").unwrap()
}

#[test]
fn propstats_preserve_escaped_ids_and_unknown_sizes() {
    let rows = resource("https://EXAMPLE.test:443/dav/A%2fb/", COLLECTION)
        + &resource(
            "/dav/A%2Fb",
            "<d:displayname>A &amp; B</d:displayname><d:resourcetype/><d:getcontentlength>0</d:getcontentlength>",
        )
        + &resource("/dav/missing-size", "<d:resourcetype/>")
        + &resource(
            "/dav/link",
            "<d:resourcetype><d:redirectref/></d:resourcetype>",
        )
        + "<d:response><d:href>/dav/inaccessible</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response>"
        + "<d:response><d:href>/dav/denied-type</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat></d:response>";
    let entries = listing::parse(&client(), "/dav/", &listing("/dav", &rows)).unwrap();
    assert_eq!(entries[0].id, "/dav/A%2fb/");
    assert_eq!(entries[0].kind, RemoteKind::Directory);
    assert_eq!(entries[1].id, "/dav/A%2Fb");
    assert_eq!(entries[1].name, "A & B");
    assert_eq!(
        entries[1].kind,
        RemoteKind::File {
            logical_bytes: Some(0)
        }
    );
    assert_eq!(
        entries[2].kind,
        RemoteKind::File {
            logical_bytes: None
        }
    );
    assert!(
        entries[3..]
            .iter()
            .all(|e| e.kind == RemoteKind::Unavailable)
    );
}

#[test]
fn rejects_parent_other_origin_other_port_queries_and_unsafe_uris() {
    for path in [
        "https://other.test/dav/x",
        "https://example.test:444/dav/x",
        "http://example.test/dav/x",
        "//other.test/x",
        "/dav-other/x",
        "/dav/sub/grandchild",
        "/dav/../x",
        "/dav/%2e%2e",
        "/dav/%252E%252E",
        "/dav/..%2fother",
        "/dav/x%5cname",
        "/dav/x?key=private",
        "https://user:pass@example.test/dav/x",
        "/dav/x#frag",
        "/dav/x%0Alog",
        "/dav/%xy",
        "relative",
    ] {
        assert!(
            listing::parse(
                &client(),
                "/dav/",
                &listing("/dav/", &resource(path, COLLECTION))
            )
            .is_err(),
            "{path}"
        );
    }
    let mut client = client();
    for folder in [
        "/other/dav",
        "https://elsewhere.test/collection",
        "/dav/%2E%2E/out",
    ] {
        assert!(matches!(
            client.list(folder, None),
            Err(RemoteError::InvalidResponse)
        ));
    }
    for url in [
        "http://example.test/",
        "https://user:pass@example.test/",
        "https://example.test:bad/",
        "https://example.test/?token=hidden",
    ] {
        assert!(WebDavClient::new(url, "", "").is_err());
    }
    assert!(WebDavClient::new("https://example.test/dav", "a:b", "test").is_err());
    assert!(WebDavClient::new("https://example.test/dav", "", "test").is_err());
}

#[test]
fn malformed_xml_and_failed_root_never_become_empty_success() {
    let client = client();
    for xml in [
        "<x/>",
        "<d:multistatus xmlns:d='DAV:'/>",
        "<!DOCTYPE a [<!ENTITY x 'test'>]><a/>",
        &listing("/dav/", &resource("/dav/", COLLECTION)),
        &format!(
            "<d:multistatus xmlns:d='DAV:'>{}</d:multistatus>",
            resource("/dav/", "<d:resourcetype/>")
        ),
    ] {
        assert!(listing::parse(&client, "/dav/", xml).is_err());
    }
    let xml = "<multistatus xmlns='DAV:'><response><href>/dav/</href><status>HTTP/1.1 403 Blocked</status></response></multistatus>";
    assert_eq!(
        listing::parse(&client, "/dav/", xml),
        Err(RemoteError::AccessDenied)
    );
}

#[test]
fn decodes_dav_xml_without_losing_unicode_names() {
    let xml = listing(
        "/dav/",
        &resource(
            "/dav/item",
            "<d:displayname>été 🐇</d:displayname><d:resourcetype/>",
        ),
    );
    let utf8 = [b"\xef\xbb\xbf".as_slice(), xml.as_bytes()].concat();
    let little: Vec<_> = [0xffu8, 0xfe]
        .into_iter()
        .chain(xml.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let big: Vec<_> = [0xfeu8, 0xff]
        .into_iter()
        .chain(xml.encode_utf16().flat_map(u16::to_be_bytes))
        .collect();
    for data in [utf8, little, big] {
        let text = listing::xml_text(&data).unwrap();
        assert_eq!(
            listing::parse(&client(), "/dav/", &text).unwrap()[0].name,
            "été 🐇"
        );
    }
    assert!(listing::xml_text(&[0xff, 0xfe, 0x02]).is_err());
}

#[test]
fn malformed_private_authorities_are_rejected_offline() {
    let url = "https://example.test/fixture/";
    for data in [
        b"".as_slice(),
        b"private",
        &[0x30, 0x02, 0x01, 0x00],
        b"-----BEGIN PRIVATE KEY-----\nAQID\n-----END PRIVATE KEY-----",
        b"-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\ntrailing",
        &vec![0; AUTHORITY_MAX_BYTES + 1],
    ] {
        assert_eq!(
            WebDavClient::with_authority(url, "", "", data).err(),
            Some(RemoteError::InvalidResponse)
        );
    }
}

#[test]
#[ignore = "launched by scripts/qualification/webdav_loopback.py with its own local HTTPS server"]
fn independent_wsgi_server_on_tls_loopback() {
    let port: u16 = std::env::var("BUNNY_DAV_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let url = format!("https://127.0.0.1:{port}/fixture/");
    let mut client = WebDavClient::new(&url, "fixture", "fixture").unwrap();
    assert_eq!(
        client.list("/fixture/", None).err(),
        Some(RemoteError::Unavailable)
    );
    let der = std::fs::read(std::env::var_os("BUNNY_DAV_TEST_ROOT_DER").unwrap()).unwrap();
    let pem = std::fs::read(std::env::var_os("BUNNY_DAV_TEST_ROOT_PEM").unwrap()).unwrap();
    let mut wrong = WebDavClient::with_authority(&url, "fixture", "invalid", &der).unwrap();
    assert_eq!(
        wrong.list("/fixture/", None).err(),
        Some(RemoteError::Authentication)
    );
    let mut client = WebDavClient::with_authority(&url, "fixture", "fixture", &pem).unwrap();
    let dirs = client.list("/fixture/", None).unwrap().entries;
    assert_eq!(dirs.len(), 1);
    assert_eq!(dirs[0].kind, RemoteKind::Directory);
    assert!(dirs[0].id.contains("%20"));
    let files = client.list(&dirs[0].id, None).unwrap().entries;
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0].kind,
        RemoteKind::File {
            logical_bytes: Some(5)
        }
    );
    assert!(files[0].id.contains("%25"));
    let mut separate = WebDavClient::new(&url, "fixture", "fixture").unwrap();
    assert_eq!(
        separate.list("/fixture/", None).err(),
        Some(RemoteError::Unavailable)
    );
    assert!(
        WebDavClient::with_authority(&url, "", "", &[pem.as_slice(), pem.as_slice()].concat())
            .is_err()
    );
}

fn read_request(stream: &TcpStream, target: &str) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut start = String::new();
    reader.read_line(&mut start).unwrap();
    assert_eq!(start, format!("PROPFIND {target} HTTP/1.1\r\n"));
    let mut length: usize = 0;
    let mut authenticated = false;
    let mut depth = false;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.trim_end().split_once(": ").unwrap();
        match key.to_ascii_lowercase().as_str() {
            "depth" => depth = value == "1",
            "authorization" => authenticated = value == "Basic dTpw",
            "content-length" => length = value.parse().unwrap(),
            _ => {}
        }
    }
    assert!(authenticated && depth);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    assert_eq!(body, PROPERTIES.as_bytes());
}

#[test]
fn wire_requests_list_once_per_folder_and_page_without_refetching() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/dav/", server.local_addr().unwrap());
    let mut client = WebDavClient::build(&address, "u", "p", false).unwrap();
    let task = thread::spawn(move || {
        let rows = resource("/dav/f%20d/", COLLECTION)
            + &(0..PAGE_SIZE)
                .map(|i| resource(&format!("/dav/{i}"), "<d:resourcetype/>"))
                .collect::<String>();
        for (target, children) in [("/dav/", rows.as_str()), ("/dav/f%20d/", "")] {
            let (mut stream, _) = server.accept().unwrap();
            read_request(&stream, target);
            let xml = listing(target, children);
            write!(
                stream,
                "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                xml.len()
            )
            .unwrap();
        }
    });
    let first = client.list("/dav/", None).unwrap();
    assert_eq!(first.entries.len(), PAGE_SIZE);
    let tail = client.list("/dav/", first.next.as_deref()).unwrap();
    assert_eq!(tail.entries.len(), 1);
    assert!(tail.next.is_none());
    assert!(
        client
            .list(&first.entries[0].id, None)
            .unwrap()
            .entries
            .is_empty()
    );
    task.join().unwrap();
}

#[test]
fn redirects_never_receive_the_authorization_and_http_failures_remain_distinct() {
    let third_party = TcpListener::bind("127.0.0.1:0").unwrap();
    let location = format!("http://{}/collect", third_party.local_addr().unwrap());
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = WebDavClient::build(
        &format!("http://{}/dav/", server.local_addr().unwrap()),
        "u",
        "p",
        false,
    )
    .unwrap();
    let task = thread::spawn(move || {
        for code in [307, 401, 403, 429, 503] {
            let (mut stream, _) = server.accept().unwrap();
            read_request(&stream, "/dav/");
            write!(stream, "HTTP/1.1 {code} Test\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        }
    });
    for error in [
        RemoteError::InvalidResponse,
        RemoteError::Authentication,
        RemoteError::AccessDenied,
        RemoteError::RateLimited {
            retry_after_seconds: None,
        },
        RemoteError::Unavailable,
    ] {
        assert_eq!(client.list("/dav/", None).err(), Some(error));
    }
    task.join().unwrap();
    third_party.set_nonblocking(true).unwrap();
    assert_eq!(
        third_party.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
