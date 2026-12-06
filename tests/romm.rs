use blowcart::config::BaseUrl;
use blowcart::romm::Romm;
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
