use super::*;

#[tokio::test]
async fn prepared_clearlogos_are_public_shared_revalidated_and_not_an_arbitrary_proxy() {
    use tower::ServiceExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut png=Vec::new();
    {
        let mut encoder=png::Encoder::new(&mut png,5,1);
        encoder.set_color(png::ColorType::Rgba);encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(&[0,0,0,0,0,0,0,255,0,0,0,0,0,0,0,255,0,0,0,0]).unwrap();
    }
    let count=Arc::new(AtomicUsize::new(0));let reads=count.clone();
    let upstream=axum::Router::new().route("/clearlogo/tt123",axum::routing::get(move |headers:axum::http::HeaderMap| {
        let png=png.clone();let reads=reads.clone();async move {
            assert!(!headers.contains_key(header::COOKIE));assert!(!headers.contains_key(header::AUTHORIZATION));
            reads.fetch_add(1,Ordering::SeqCst);([(header::CONTENT_TYPE,"image/png")],png)
        }
    }));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let address=listener.local_addr().unwrap();
    let server=crate::test_support::spawn(async move { axum::serve(listener,upstream).await.unwrap(); });
    let app=crate::auth_integration_tests::fixture();app.images.deliver_from(url::Url::parse(&format!("http://{address}/")).unwrap());
    let router=crate::router(app);
    let first=router.clone().oneshot(axum::http::Request::builder().uri("/api/images/clearlogo/v1/tt123.png")
        .header(header::COOKIE,"untrusted=private").body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(first.status(),StatusCode::OK);
    assert_eq!(first.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],"*");
    assert!(!first.headers().contains_key(header::SET_COOKIE));
    assert!(first.headers()[header::CACHE_CONTROL].to_str().unwrap().contains("s-maxage=604800"));
    let etag=first.headers()[header::ETAG].clone();
    let bytes=axum::body::to_bytes(first.into_body(),1024*1024).await.unwrap();
    let mut reader=png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
    assert_eq!((reader.info().width,reader.info().height),(3,1));
    let mut output=vec![0;reader.output_buffer_size()];reader.next_frame(&mut output).unwrap();
    assert_eq!(output,[244,242,238,255,244,242,238,0,244,242,238,255]);
    let second=router.clone().oneshot(axum::http::Request::builder().uri("/api/images/clearlogo/v1/tt123.png")
        .header(header::IF_NONE_MATCH,etag).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(second.status(),StatusCode::NOT_MODIFIED);assert_eq!(count.load(Ordering::SeqCst),1);
    let invalid=router.oneshot(axum::http::Request::builder().uri("/api/images/clearlogo/v1/arbitrary")
        .body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(invalid.status(),StatusCode::BAD_REQUEST);assert_eq!(count.load(Ordering::SeqCst),1);
    server.abort();
}
#[tokio::test]
async fn clearlogo_for_text_title_answers_404_cached_and_revalidated_like_an_image() {
    use tower::ServiceExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    fn letters_png(colours: &[[u8; 4]]) -> Vec<u8> {
        let (width, height) = (640u32, 180u32);
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for (index, colour) in colours.iter().enumerate() {
            let left = 20u32 + index as u32 * 100;
            for y in 20..140 {
                for x in left..left + 70 {
                    let at = ((y * width + x) * 4) as usize;
                    pixels[at..at + 4].copy_from_slice(colour);
                }
            }
        }
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(&pixels).unwrap();
        png
    }
    const NAVY: [u8; 4] = [0x0A, 0x10, 0x3C, 255];
    const RED: [u8; 4] = [0xE6, 0x1E, 0x1E, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    let dark = letters_png(&[NAVY, NAVY, NAVY, NAVY, NAVY, RED]);
    let light = letters_png(&[WHITE; 6]);
    let generation = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let upstream_generation = generation.clone();
    let upstream_reads = reads.clone();
    let upstream = axum::Router::new().route(
        "/clearlogo/tt578",
        axum::routing::get(move || {
            let generation = upstream_generation.clone();
            let reads = upstream_reads.clone();
            let dark = dark.clone();
            let light = light.clone();
            async move {
                reads.fetch_add(1, Ordering::SeqCst);
                if generation.load(Ordering::SeqCst) == 0 { dark } else { light }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let app = crate::auth_integration_tests::fixture();
    app.images.deliver_from(url::Url::parse(&format!("http://{address}/")).unwrap());
    let images = app.images.clone();
    let router = crate::router(app);
    let fetch = move |uri: &'static str, conditional: Option<String>| {
        let router = router.clone();
        async move {
            let mut request = axum::http::Request::builder().uri(uri);
            if let Some(etag) = conditional { request = request.header(header::IF_NONE_MATCH, etag); }
            router.oneshot(request.body(axum::body::Body::empty()).unwrap()).await.unwrap()
        }
    };
    let uri = "/api/images/clearlogo/v1/tt578.png";
    let first = fetch(uri, None).await;
    assert_eq!(first.status(), StatusCode::NOT_FOUND);
    assert_eq!(first.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert!(!first.headers().contains_key(header::SET_COOKIE));
    let policy = first.headers()[header::CACHE_CONTROL].to_str().unwrap().to_owned();
    assert!(policy.contains("max-age=86400") && policy.contains("s-maxage=604800") && policy.contains("stale-while-revalidate=604800"));
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert!(axum::body::to_bytes(first.into_body(), 1024).await.unwrap().is_empty());
    let cached = fetch(uri, None).await;
    assert_eq!(cached.status(), StatusCode::NOT_FOUND);
    assert_eq!(cached.headers()[header::ETAG], etag.as_str());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let revalidated = fetch(uri, Some(etag.clone())).await;
    assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(revalidated.headers()[header::ETAG], etag.as_str());
    assert_eq!(revalidated.headers()[header::CACHE_CONTROL], policy.as_str());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    images.expire().await;
    let unchanged = fetch(uri, Some(etag.clone())).await;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    generation.store(1, Ordering::SeqCst);
    images.expire().await;
    let replaced = fetch(uri, Some(etag.clone())).await;
    assert_eq!(replaced.status(), StatusCode::OK);
    assert_ne!(replaced.headers()[header::ETAG], etag.as_str());
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    assert!(!axum::body::to_bytes(replaced.into_body(), 1024 * 1024).await.unwrap().is_empty());
    let v2 = fetch("/api/images/clearlogo/v2/tt578.png", None).await;
    assert_eq!(v2.status(), StatusCode::OK);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    server.abort();
}
#[test]
fn descriptors_accept_only_public_provider_images_and_rewrite_asset_fields_only() {
    for href in [
        "https://simkl.in/episodes/12/abcdef_w.webp",
        "https://wsrv.nl/?url=https://simkl.in/episodes/12/abcdef_w.webp&q=90",
        "/api/images/simkl/episodes/12/abcdef_w.webp",
        "https://native.example:18451/api/images/simkl/episodes/12/abcdef_w.webp",
    ] {
        let image = descriptor::Image::href(href).unwrap();
        assert_eq!(
            image.proxy(),
            "/api/images/simkl/episodes/12/abcdef_w.webp"
        );
    }
    for href in [
        "https://user:pass@simkl.in/episodes/x_w.webp",
        "https://wsrv.nl/?url=http://127.0.0.1/file",
        "https://simkl.in/episodes/../secret_w.webp",
        "https://evil.example/episodes/a_w.webp",
        "https://simkl.in/episodes/a_w.webp?token=secret",
        "https://simkl.in/episodes/a_w.html",
    ] {
        assert!(descriptor::Image::href(href).is_none(), "bad descriptor");
    }
    for (folder, asset) in [
        ("other", "a_w.webp"),
        ("episodes", "a_d.jpg"),
        ("episodes", "../../secret_w.webp"),
        ("fanart", "a_d.webp"),
        ("posters", "a_xl.webp"),
        ("episodes", "a_s.webp"),
        ("fanart", "a_s192.webp"),
        ("posters", "a_m.html"),
    ] {
        assert!(descriptor::Image::parts(folder, asset).is_none());
    }
    let mut value = json!({"card":{"landscape":"https://wsrv.nl/?url=https://simkl.in/episodes/12/abcdef_w.webp","description":"https://simkl.in/episodes/12/abcdef_w.webp","logo":"https://images.metahub.space/logo/medium/tt123/img"},"credentials":{"url":"https://simkl.in/episodes/12/abcdef_w.webp"}});
    rewrite(&mut value, "proxy", None, None);
    assert_eq!(
        value["card"]["landscape"],
        "/api/images/simkl/episodes/12/abcdef_w.webp"
    );
    assert_eq!(
        value["card"]["description"],
        "https://simkl.in/episodes/12/abcdef_w.webp"
    );
    assert!(
        value["card"]["logo"]
            .as_str()
            .unwrap()
            .starts_with("https://images.metahub.space/")
    );
    assert_eq!(
        value["credentials"]["url"],
        "https://simkl.in/episodes/12/abcdef_w.webp"
    );
}
#[test]
fn descriptors_accept_every_size_and_extension_simkl_serves() {
    for (folder, asset) in [
        ("posters", "11/abc_s.webp"),
        ("posters", "11/abc_cm.webp"),
        ("posters", "11/abc_c.webp"),
        ("posters", "11/abc_ca.jpg"),
        ("posters", "11/abc_m.webp"),
        ("episodes", "12/abc_c.webp"),
        ("episodes", "12/abc_m.jpg"),
        ("fanart", "11/abc_mobile.webp"),
        ("fanart", "11/abc_s48.webp"),
        ("fanart", "11/abc_d.jpg"),
        ("posters", "11/abc_m.gif"),
        ("episodes", "12/abc_c.gif"),
    ] {
        assert_eq!(
            descriptor::Image::parts(folder, asset)
                .unwrap_or_else(|| panic!("{asset}"))
                .proxy(),
            format!("/api/images/simkl/{folder}/{asset}")
        );
    }
    assert_eq!(
        descriptor::Image::href("https://simkl.in/fanart/11/abc_w.gif")
            .unwrap()
            .direct(),
        "https://simkl.in/fanart/11/abc_medium.gif"
    );
}
#[tokio::test]
async fn negotiation_preserves_legacy_and_changes_only_opt_in_json_assets() {
    use tower::ServiceExt;
    let state = crate::auth_integration_tests::fixture();
    let app=axum::Router::new().route("/",axum::routing::get(||async{axum::Json(json!({"poster":"https://wsrv.nl/?url=https://simkl.in/posters/12/abcdef_m.webp&q=90"}))})).layer(middleware::from_fn_with_state(state, negotiate));
    for (mode, prefix) in [
        (None, "https://wsrv.nl/"),
        (Some("direct"), "https://simkl.in/"),
        (Some("proxy"), "/api/images/simkl/"),
    ] {
        let mut request = axum::http::Request::builder().uri("/");
        if let Some(mode) = mode {
            request = request.header("x-viptv-image-delivery", mode);
        }
        let response = app
            .clone()
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 10000)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert!(value["poster"].as_str().unwrap().starts_with(prefix));
    }
    let app = crate::auth_integration_tests::fixture();
    let response = crate::router(app)
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/images/simkl/other/a_w.webp")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn public_image_preflight_requires_no_account_and_allows_public_image_headers() {
    use tower::ServiceExt;
    let app = crate::auth_integration_tests::fixture();
    let response = crate::router(app)
        .oneshot(
            axum::http::Request::builder()
                .method("OPTIONS")
                .uri("/api/images/simkl/episodes/12/abcdef_w.webp")
                .header(header::ORIGIN, "https://public-view.example")
                .header(
                    header::ACCESS_CONTROL_REQUEST_HEADERS,
                    "x-viptv-image-delivery",
                )
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert!(
        response.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS]
            .to_str()
            .unwrap()
            .contains("x-viptv-image-delivery")
    );
    assert!(!response.headers().contains_key(header::SET_COOKIE));
}

#[tokio::test]
async fn stable_descriptor_urls_revalidate_and_a_replaced_upstream_image_gets_a_new_etag() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;
    let generation = Arc::new(AtomicUsize::new(0));
    let count = generation.clone();
    let upstream = axum::Router::new().route(
        "/posters/11/abc_m.webp",
        axum::routing::get(move || {
            let count = count.clone();
            async move {
                let mut body = b"RIFF\x10\0\0\0WEBP".to_vec();
                body.push(b'0' + count.load(Ordering::SeqCst) as u8);
                ([(header::CONTENT_TYPE, "image/webp")], body)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let app = crate::auth_integration_tests::fixture();
    app.images
        .deliver_from(url::Url::parse(&format!("http://{address}/")).unwrap());
    let images = app.images.clone();
    let router = crate::router(app);
    let fetch = move |conditional: Option<String>| {
        let router = router.clone();
        async move {
            let mut request =
                axum::http::Request::builder().uri("/api/images/simkl/posters/11/abc_m.webp");
            if let Some(etag) = conditional {
                request = request.header(header::IF_NONE_MATCH, etag);
            }
            router
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap()
        }
    };
    let first = fetch(None).await;
    assert_eq!(first.status(), StatusCode::OK);
    let cache_control = first.headers()[header::CACHE_CONTROL]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        !cache_control.contains("immutable"),
        "stable descriptors must stay revalidatable: {cache_control}"
    );
    let max_age = cache_control
        .split("max-age=")
        .nth(1)
        .and_then(|value| value.split(',').next()?.trim().parse::<u64>().ok())
        .unwrap();
    assert!(
        max_age > 0 && max_age <= MAX_AGE.as_secs(),
        "advertised freshness must not outlive the server copy: {max_age}"
    );
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert!(axum::body::to_bytes(first.into_body(), 10000)
        .await
        .unwrap()
        .ends_with(b"0"));
    let unchanged = fetch(Some(etag.clone())).await;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(unchanged.headers()[header::ETAG], etag.as_str());
    assert_eq!(unchanged.headers()[header::CACHE_CONTROL], cache_control.as_str());
    assert!(axum::body::to_bytes(unchanged.into_body(), 10000)
        .await
        .unwrap()
        .is_empty());
    generation.store(1, Ordering::SeqCst);
    images.expire().await;
    let replaced = fetch(Some(etag.clone())).await;
    assert_eq!(replaced.status(), StatusCode::OK);
    let new_etag = replaced.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_ne!(new_etag, etag);
    assert!(axum::body::to_bytes(replaced.into_body(), 10000)
        .await
        .unwrap()
        .ends_with(b"1"));
    assert_eq!(
        fetch(Some("*".into())).await.status(),
        StatusCode::NOT_MODIFIED
    );
    assert_eq!(
        fetch(Some("\"0000000000000000\"".into())).await.status(),
        StatusCode::OK
    );
    server.abort();
}
#[test]
fn widths_pick_the_smallest_simkl_variant_that_covers_the_slot_without_exceeding_the_requested_one() {
    for (folder, asset, width, expected) in [
        ("posters", "11/abc_m.webp", 150, "11/abc_c.webp"),
        ("posters", "11/abc_m.webp", 171, "11/abc_ca.webp"),
        ("posters", "11/abc_m.webp", 1, "11/abc_s.webp"),
        ("posters", "11/abc_m.webp", 3840, "11/abc_m.webp"),
        ("posters", "11/abc_c.webp", 340, "11/abc_c.webp"),
        ("posters", "11/abc_w.webp", 40, "11/abc_w.webp"),
        ("fanart", "11/abc_w.webp", 64, "11/abc_mobile.webp"),
        ("fanart", "11/abc_medium.webp", 48, "11/abc_s48.webp"),
        ("fanart", "11/abc_d.jpg", 2000, "11/abc_d.jpg"),
        ("fanart", "11/abc_medium.webp", 2000, "11/abc_medium.webp"),
        ("episodes", "12/abc_w.webp", 200, "12/abc_c.webp"),
    ] {
        assert_eq!(
            descriptor::Image::parts(folder, asset).unwrap().fitting(width).asset,
            expected,
            "{folder}/{asset} at {width}"
        );
    }
}
#[tokio::test]
async fn sized_proxy_requests_fetch_the_matching_variant_with_long_lived_caching_and_reject_other_parameters() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let upstream = axum::Router::new().route(
        "/posters/11/abc_c.webp",
        axum::routing::get(move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                ([(header::CONTENT_TYPE, "image/webp")], b"RIFF\x10\0\0\0WEBPsmall".to_vec())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let app = crate::auth_integration_tests::fixture();
    app.images.deliver_from(url::Url::parse(&format!("http://{address}/")).unwrap());
    let router = crate::router(app);
    let get = |uri: &str| {
        let request = axum::http::Request::builder().uri(uri).body(axum::body::Body::empty()).unwrap();
        router.clone().oneshot(request)
    };
    for uri in ["/api/images/simkl/posters/11/abc_m.webp?w=150", "/api/images/simkl/posters/11/abc_c.webp?w=170"] {
        let response = get(uri).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        let policy = response.headers()[header::CACHE_CONTROL].to_str().unwrap().to_owned();
        assert!(policy.contains("max-age=86400") && policy.contains("stale-while-revalidate="), "{policy}");
        assert!(axum::body::to_bytes(response.into_body(), 1000).await.unwrap().ends_with(b"small"));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    for query in ["w=0", "w=3841", "w=99999", "w=abc", "w=", "h=150", "w=150&blur=20", "w=150&w=170", "blur=20"] {
        let response = get(&format!("/api/images/simkl/posters/11/abc_m.webp?{query}")).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn live_logo_proxy_serves_only_registered_urls_with_cors_and_caching() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let upstream = axum::Router::new().route(
        "/USA/abclocal.png",
        axum::routing::get(move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                ([(header::CONTENT_TYPE, "image/png")], b"\x89PNG\r\n\x1a\nlogo".to_vec())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let app = crate::auth_integration_tests::fixture();
    app.images.deliver_from(url::Url::parse(&format!("http://{address}/")).unwrap());
    let raw_url = format!("http://{address}/USA/abclocal.png");
    let proxied = app.images.register_live_url(&raw_url).expect("valid logo url");
    assert!(proxied.starts_with("/api/images/live/"));
    let router = crate::router(app);

    // Unknown or arbitrary digests are rejected (never an open proxy).
    for bad in ["/api/images/live/00000000000000000000000000000000", "/api/images/live/not-a-digest"] {
        let resp = router.clone().oneshot(axum::http::Request::builder().uri(bad).body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{bad}");
    }

    // Registered live logo is served with CORS, nosniff, ETag, and cached on second read.
    let first = router.clone().oneshot(axum::http::Request::builder().uri(&proxied).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert_eq!(first.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(first.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(axum::body::to_bytes(first.into_body(), 1000).await.unwrap().as_ref(), b"\x89PNG\r\n\x1a\nlogo");

    let second = router.clone().oneshot(
        axum::http::Request::builder()
            .uri(&proxied)
            .header(header::IF_NONE_MATCH, etag)
            .body(axum::body::Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn live_channels_negotiation_rewrites_logos_even_with_gzip_accept_encoding() {
    use flate2::read::GzDecoder;
    use std::io::Read;
    use tower::ServiceExt;
    let state = crate::auth_integration_tests::fixture();
    let app = axum::Router::new()
        .route(
            "/profiles/1/live/channels",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "channels": [{
                        "id": "ch:1",
                        "card": {
                            "title": "ABC Localish",
                            "landscape": "https://go4.pw/USA/abclocal.png",
                            "poster": "https://go4.pw/USA/abclocal.png"
                        }
                    }]
                }))
            }),
        )
        .layer(middleware::from_fn_with_state(state, negotiate))
        .layer(tower_http::compression::CompressionLayer::new());
    let resp = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/profiles/1/live/channels")
                .header(header::ACCEPT_ENCODING, "gzip")
                .header("x-viptv-image-delivery", "proxy")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let encoded = resp.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).map(str::to_owned);
    assert_eq!(encoded.as_deref(), Some("gzip"));
    let raw = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let mut out = Vec::new();
    GzDecoder::new(raw.as_ref()).read_to_end(&mut out).unwrap();
    let body: Value = serde_json::from_slice(&out).unwrap();
    let logo = body["channels"][0]["card"]["landscape"].as_str().unwrap_or_default();
    assert!(logo.starts_with("/api/images/live/"), "expected proxied live logo, got: {logo}");
}
