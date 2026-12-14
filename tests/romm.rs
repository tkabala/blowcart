use blowcart::config::{BaseUrl, Config, RommConfig};
use blowcart::play;
use blowcart::romm::{Download, Flow, Ingest, Romm, SessionEntry};
use mockito::Matcher;

const PLATFORMS: &str = include_str!("fixtures/romm/platforms.json");
const PAGE1: &str = include_str!("fixtures/romm/roms_page1.json");
const PAGE2: &str = include_str!("fixtures/romm/roms_page2.json");
const EXCHANGE: &str = include_str!("fixtures/romm/exchange.json");

fn client(server: &mockito::Server, token: Option<&str>) -> Romm {
    Romm::new(
        BaseUrl::parse(&server.url()).unwrap(),
        token.map(String::from),
    )
    .unwrap()
}

#[test]
fn exchange_returns_token() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("POST", "/api/client-tokens/exchange")
        .match_body(Matcher::Json(serde_json::json!({"code": "ABCD-1234"})))
        .with_header("content-type", "application/json")
        .with_body(EXCHANGE)
        .create();

    let token = client(&server, None)
        .exchange_pair_code("ABCD-1234")
        .unwrap();

    assert_eq!(token, "rmm_fake_token_0123456789");
    m.assert();
}

#[test]
fn sends_bearer() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/api/platforms")
        .match_header("authorization", "Bearer t0k")
        .with_body(PLATFORMS)
        .create();

    let platforms = client(&server, Some("t0k")).platforms().unwrap();

    m.assert();
    assert_eq!(platforms.len(), 3);
    assert_eq!(platforms[1].fs_slug, "snes");
    assert_eq!(platforms[1].id, 2);
}

#[test]
fn roms_follows_pagination() {
    let mut server = mockito::Server::new();
    let p1 = server
        .mock("GET", "/api/roms")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("platform_ids".into(), "2".into()),
            Matcher::UrlEncoded("offset".into(), "0".into()),
            Matcher::UrlEncoded("limit".into(), "2".into()),
        ]))
        .with_body(PAGE1)
        .expect(1)
        .create();
    let p2 = server
        .mock("GET", "/api/roms")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("platform_ids".into(), "2".into()),
            Matcher::UrlEncoded("offset".into(), "2".into()),
        ]))
        .with_body(PAGE2)
        .expect(1)
        .create();

    let roms = client(&server, Some("t0k"))
        .with_page_size(2)
        .roms(2)
        .unwrap();

    p1.assert();
    p2.assert();
    assert_eq!(roms.len(), 3);
    let ct = &roms[0];
    assert_eq!(ct.fs_name, "Chrono Trigger (USA).sfc");
    assert_eq!(ct.fs_size_bytes, 4_194_304);
    assert_eq!(
        ct.path_cover_large.as_deref(),
        Some("roms/2/101/cover/big.png?ts=1")
    );
    let md = ct.metadatum.as_ref().unwrap();
    assert_eq!(md.developers, ["Square"]);
    assert_eq!(md.first_release_date, Some(795_225_600_000));
    assert!(roms[2].has_multiple_files);
    assert_eq!(roms[1].sha1_hash, None);
}

#[test]
fn http_401_is_auth_error() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/api/platforms")
        .with_status(401)
        .create();

    let err = client(&server, Some("bad")).platforms().unwrap_err();

    assert!(
        format!("{err:#}").contains("token rejected, run login again"),
        "{err:#}"
    );
}

#[test]
fn cover_bytes_fetches_resource() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/assets/romm/resources/roms/2/101/cover/big.png")
        .match_query(Matcher::UrlEncoded("ts".into(), "1".into()))
        .with_body([0x89, b'P', b'N', b'G'])
        .create();

    let bytes = client(&server, Some("t0k"))
        .cover_bytes("roms/2/101/cover/big.png?ts=1")
        .unwrap();

    m.assert();
    assert_eq!(bytes, [0x89, b'P', b'N', b'G']);
}

#[test]
fn esde_running_false_in_test_env() {
    assert!(!blowcart::esde::running::esde_running());
}

// ---- download ----

fn dl(
    c: &Romm,
    name: &str,
    dest: &std::path::Path,
    cb: &mut dyn FnMut(u64, Option<u64>) -> Flow,
) -> anyhow::Result<Download> {
    c.download(7, name, dest, cb)
}

#[test]
fn download_whole_file() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::UrlEncoded("purpose".into(), "play".into()))
        .match_header("authorization", "Bearer tok")
        .with_status(200)
        .with_body("0123456789")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("A.sfc");
    let mut last = None;
    let r = dl(
        &client(&server, Some("tok")),
        "A.sfc",
        &dest,
        &mut |d, t| {
            last = Some((d, t));
            Flow::Continue
        },
    )
    .unwrap();
    assert!(matches!(r, Download::Complete));
    assert_eq!(last, Some((10, Some(10))));
    assert_eq!(std::fs::read(&dest).unwrap(), b"0123456789");
    m.assert();
}

#[test]
fn download_resumes_with_range() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::Any)
        .match_header("range", "bytes=4-")
        .with_status(206)
        .with_header("content-range", "bytes 4-9/10")
        .with_body("456789")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("A.sfc");
    std::fs::write(&dest, b"0123").unwrap();
    let mut last = None;
    let r = dl(
        &client(&server, Some("tok")),
        "A.sfc",
        &dest,
        &mut |d, t| {
            last = Some((d, t));
            Flow::Continue
        },
    )
    .unwrap();
    assert!(matches!(r, Download::Complete));
    assert_eq!(last, Some((10, Some(10))));
    assert_eq!(std::fs::read(&dest).unwrap(), b"0123456789");
    m.assert();
}

#[test]
fn download_restarts_when_range_ignored() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("0123456789")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("A.sfc");
    std::fs::write(&dest, b"junk").unwrap();
    let r = dl(&client(&server, None), "A.sfc", &dest, &mut |_, _| {
        Flow::Continue
    })
    .unwrap();
    assert!(matches!(r, Download::Complete));
    assert_eq!(std::fs::read(&dest).unwrap(), b"0123456789");
    m.assert();
}

#[test]
fn download_416_means_complete() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::Any)
        .match_header("range", "bytes=10-")
        .with_status(416)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("A.sfc");
    std::fs::write(&dest, b"0123456789").unwrap();
    let r = dl(&client(&server, None), "A.sfc", &dest, &mut |_, _| {
        Flow::Continue
    })
    .unwrap();
    assert!(matches!(r, Download::Complete));
    assert_eq!(std::fs::read(&dest).unwrap(), b"0123456789");
    m.assert();
}

#[test]
fn download_cancel_keeps_partial() {
    let mut server = mockito::Server::new();
    let body = vec![7u8; 300_000];
    let _m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(body.clone())
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("A.sfc");
    let r = dl(&client(&server, None), "A.sfc", &dest, &mut |_, _| {
        Flow::Cancel
    })
    .unwrap();
    assert!(matches!(r, Download::Cancelled));
    let got = std::fs::read(&dest).unwrap();
    assert!(!got.is_empty() && got.len() <= body.len());
    assert!(got.iter().all(|b| *b == 7));
}

#[test]
fn download_encodes_file_name() {
    let mut server = mockito::Server::new();
    let m = server
        .mock(
            "GET",
            "/api/roms/7/content/Pok%C3%A9mon%20%26%20Friends%20%231%20(Japan).sfc",
        )
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("x")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    dl(
        &client(&server, None),
        "Pokémon & Friends #1 (Japan).sfc",
        &dest,
        &mut |_, _| Flow::Continue,
    )
    .unwrap();
    m.assert();
}

#[test]
fn download_encodes_reserved_characters() {
    let mut server = mockito::Server::new();
    // `'` is a sub-delim RFC 3986 allows literally in a segment, and the encoder keeps it.
    let m = server
        .mock("GET", "/api/roms/7/content/100%25%3F%20a%2Fb%20Mario's.sfc")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("x")
        .create();
    let dir = tempfile::tempdir().unwrap();
    dl(
        &client(&server, None),
        "100%? a/b Mario's.sfc",
        &dir.path().join("out"),
        &mut |_, _| Flow::Continue,
    )
    .unwrap();
    m.assert();
}

#[test]
fn download_404_says_run_sync() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::Any)
        .with_status(404)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let err = dl(
        &client(&server, None),
        "A.sfc",
        &dir.path().join("A.sfc"),
        &mut |_, _| Flow::Continue,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("run sync"), "{err:#}");
}

#[test]
fn download_500_is_retryable() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::Any)
        .with_status(500)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let err = dl(
        &client(&server, None),
        "A.sfc",
        &dir.path().join("A.sfc"),
        &mut |_, _| Flow::Continue,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("500"), "{err:#}");
    assert!(blowcart::error::is_retryable(&err), "{err:#}");
}

#[test]
fn download_404_not_retryable() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/api/roms/7/content/A.sfc")
        .match_query(Matcher::Any)
        .with_status(404)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let err = dl(
        &client(&server, None),
        "A.sfc",
        &dir.path().join("A.sfc"),
        &mut |_, _| Flow::Continue,
    )
    .unwrap_err();
    assert!(!blowcart::error::is_retryable(&err), "{err:#}");
}

#[test]
fn download_interrupted_is_retryable() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nabcde")
            .unwrap();
        s.flush().unwrap();
        // drop: the body ends short of its Content-Length
    });
    let c = Romm::new(BaseUrl::parse(&format!("http://{addr}")).unwrap(), None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("A.sfc");
    let err = c
        .download(7, "A.sfc", &dest, &mut |_, _| Flow::Continue)
        .unwrap_err();
    assert!(blowcart::error::is_retryable(&err), "{err:#}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"abcde");
    h.join().unwrap();
}

#[test]
fn download_stall_errors_and_keeps_partial() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nabcde")
            .unwrap();
        s.flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(4)); // stall, stay open
    });
    let c = Romm::new(BaseUrl::parse(&format!("http://{addr}")).unwrap(), None)
        .unwrap()
        .with_download_timeout(std::time::Duration::from_millis(500))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("A.sfc");
    let start = std::time::Instant::now();
    let r = c.download(7, "A.sfc", &dest, &mut |_, _| Flow::Continue);
    assert!(r.is_err());
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(std::fs::read(&dest).unwrap(), b"abcde");
    h.join().unwrap();
}

// ---- file list and per-file download ----

const ROM_DETAIL: &str = include_str!("fixtures/romm/rom_detail.json");

fn detail(i: usize) -> String {
    let v: serde_json::Value = serde_json::from_str(ROM_DETAIL).unwrap();
    v[i].to_string()
}

#[test]
fn rom_files_parses_detail() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("GET", "/api/roms/5624")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(detail(0))
        .create();
    let files = client(&server, Some("tok")).rom_files(5624).unwrap();
    assert_eq!(files.len(), 4);
    assert_eq!(files[1].id, 9002);
    assert_eq!(files[1].file_name, "Game & Co (Disc 1).bin");
    assert_eq!(files[1].file_size_bytes, 700);
    assert!(files[1].sha1_hash.is_some());
    assert_eq!(files[1].archive_members, None);
    m.assert();
}

#[test]
fn rom_files_archive_members() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/api/roms/77")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(detail(1))
        .create();
    let files = client(&server, None).rom_files(77).unwrap();
    assert_eq!(files.len(), 1);
    let members = files[0].archive_members.as_ref().unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].name, "Pack.cue");
    assert_eq!(members[1].sha1_hash, None);
}

#[test]
fn rom_files_without_files_fails() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/api/roms/77")
        .with_body(r#"{"id": 77}"#)
        .create();
    assert!(client(&server, None).rom_files(77).is_err());
}

#[test]
fn download_file_uses_file_id() {
    let mut server = mockito::Server::new();
    let m = server
        .mock(
            "GET",
            "/api/roms/9002/files/content/Game%20%26%20Co%20(Disc%201).bin",
        )
        .match_header("range", "bytes=5-")
        .with_status(206)
        .with_header("content-range", "bytes 5-9/10")
        .with_body("56789")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("x.bin");
    std::fs::write(&dest, b"01234").unwrap();
    let r = client(&server, None)
        .download_file(9002, "Game & Co (Disc 1).bin", &dest, &mut |_, _| {
            Flow::Continue
        })
        .unwrap();
    assert!(matches!(r, Download::Complete));
    assert_eq!(std::fs::read(&dest).unwrap(), b"0123456789");
    m.assert();
}

const PLAY_SESSIONS: &str = include_str!("fixtures/romm/play_sessions.json");

fn entries() -> Vec<SessionEntry> {
    (0..3)
        .map(|i| SessionEntry {
            rom_id: 7 + i,
            start_time: "2026-12-14T10:00:00.000Z".into(),
            end_time: "2026-12-14T10:01:00.000Z".into(),
            duration_ms: 60000,
        })
        .collect()
}

#[test]
fn play_sessions_maps_results() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("POST", "/api/play-sessions")
        .match_body(Matcher::Json(serde_json::json!({
            "device_id": "dev-1",
            "sessions": [
                {"rom_id": 7, "start_time": "2026-12-14T10:00:00.000Z", "end_time": "2026-12-14T10:01:00.000Z", "duration_ms": 60000},
                {"rom_id": 8, "start_time": "2026-12-14T10:00:00.000Z", "end_time": "2026-12-14T10:01:00.000Z", "duration_ms": 60000},
                {"rom_id": 9, "start_time": "2026-12-14T10:00:00.000Z", "end_time": "2026-12-14T10:01:00.000Z", "duration_ms": 60000},
            ]
        })))
        .with_status(201)
        .with_header("content-type", "application/json")
        .with_body(PLAY_SESSIONS)
        .create();

    let got = client(&server, Some("t"))
        .play_sessions(Some("dev-1"), &entries())
        .unwrap();

    assert_eq!(
        got,
        vec![
            Ingest::Created,
            Ingest::Duplicate,
            Ingest::Error("end_time is too far in the future".into())
        ]
    );
    m.assert();
}

#[test]
fn play_sessions_without_device_has_no_device_key() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("POST", "/api/play-sessions")
        .match_body(Matcher::Regex(r#"^\{"sessions":\[.*\]\}$"#.into()))
        .with_status(201)
        .with_body(PLAY_SESSIONS)
        .create();
    client(&server, Some("t"))
        .play_sessions(None, &entries())
        .unwrap();
    m.assert();
}

#[test]
fn play_sessions_missing_index_is_error() {
    let mut server = mockito::Server::new();
    server
        .mock("POST", "/api/play-sessions")
        .with_status(201)
        .with_body(r#"{"results":[{"index":1,"status":"created","id":5,"detail":null}]}"#)
        .create();
    let got = client(&server, Some("t"))
        .play_sessions(None, &entries())
        .unwrap();
    assert!(matches!(got[0], Ingest::Error(_)));
    assert_eq!(got[1], Ingest::Created);
    assert!(matches!(got[2], Ingest::Error(_)));
}

#[test]
fn register_device_returns_id() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("POST", "/api/devices")
        .match_body(Matcher::PartialJson(
            serde_json::json!({"name": "ally", "client": "blowcart"}),
        ))
        .with_status(200)
        .with_body(r#"{"device_id":"abc","name":"ally","created_at":"2026-12-14T00:00:00"}"#)
        .create();
    assert_eq!(
        client(&server, Some("t")).register_device("ally").unwrap(),
        "abc"
    );
    m.assert();
}

#[test]
fn device_id_registers_once_and_saves() {
    let mut server = mockito::Server::new();
    let m = server
        .mock("POST", "/api/devices")
        .with_status(200)
        .with_body(r#"{"device_id":"abc","name":"x","created_at":"2026-12-14T00:00:00"}"#)
        .expect(1)
        .create();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = Config {
        romm: RommConfig {
            url: BaseUrl::parse(&server.url()).unwrap(),
            device_id: None,
        },
        esde: Default::default(),
        sync: Default::default(),
        platform_map: Default::default(),
        cache: Default::default(),
        play: Default::default(),
    };
    let romm = client(&server, Some("t"));

    assert_eq!(play::device_id(&mut cfg, &path, &romm).unwrap(), "abc");
    assert_eq!(play::device_id(&mut cfg, &path, &romm).unwrap(), "abc");
    assert_eq!(
        blowcart::config::load(&path)
            .unwrap()
            .romm
            .device_id
            .as_deref(),
        Some("abc")
    );
    m.assert();
}
