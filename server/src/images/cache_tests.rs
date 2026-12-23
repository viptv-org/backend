use super::*;
#[tokio::test]
async fn clearlogos_follow_validated_redirects_then_normalize_and_cache_the_image() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let routes = axum::Router::new()
        .route("/redirect", axum::routing::get(|| async {
            (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "/image")])
        }))
        .route("/private", axum::routing::get(|| async {
            (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "http://169.254.169.254/image")])
        }))
        .route("/image", axum::routing::get(move |headers: axum::http::HeaderMap| {
            let count = count.clone();
            async move {
                assert!(!headers.contains_key(header::AUTHORIZATION));
                assert!(!headers.contains_key(header::COOKIE));
                count.fetch_add(1, Ordering::SeqCst);
                let mut bytes = Vec::new();
                {
                    let mut encoder = png::Encoder::new(&mut bytes, 5, 1);
                    encoder.set_color(png::ColorType::GrayscaleAlpha);
                    encoder.set_depth(png::BitDepth::Eight);
                    encoder.write_header().unwrap().write_image_data(&[0,0, 0,255, 0,0, 0,255, 0,0]).unwrap();
                }
                bytes
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let service = Service::new();
    let target = url::Url::parse(&format!("http://{address}/redirect")).unwrap();
    let image = descriptor::Image::clearlogo("tt1234").unwrap();
    let asset = service.fetch(image.clone(), Some(target.clone())).await.unwrap();
    assert_eq!(asset.content_type, "image/png");
    let mut reader = png::Decoder::new(std::io::Cursor::new(&asset.bytes)).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size()];
    let output = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((output.width, output.height, output.color_type), (3, 1, png::ColorType::Rgba));
    assert_eq!(&pixels[..output.buffer_size()], &[244,242,238,255, 244,242,238,0, 244,242,238,255]);
    let cached = service.fetch(image, Some(target.clone())).await.unwrap();
    assert_eq!(cached.etag, asset.etag);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(service.fetch(
        descriptor::Image::parts("posters", "redirect_m.png").unwrap(),
        Some(target),
    ).await.err().unwrap().0, StatusCode::BAD_GATEWAY);
    assert_eq!(service.fetch(
        descriptor::Image::clearlogo("tt5678").unwrap(),
        Some(url::Url::parse(&format!("http://{address}/private")).unwrap()),
    ).await.err().unwrap().0, StatusCode::BAD_GATEWAY);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn fetches_are_bounded_coalesced_cached_and_never_forward_inbound_credentials() {
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let router = axum::Router::new()
        .route(
            "/image",
            get(move |headers: axum::http::HeaderMap| {
                let count = count.clone();
                async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    assert!(!headers.contains_key(header::COOKIE));
                    count.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    (
                        [(header::CONTENT_TYPE, "text/html")],
                        b"RIFF\x10\0\0\0WEBPtest".to_vec(),
                    )
                }
            }),
        )
        .route("/large", get(|| async { vec![0u8; 2 * 1024 * 1024 + 1] }))
        .route(
            "/html",
            get(|| async { b"<html>access denied</html>".to_vec() }),
        )
        .route(
            "/redirect",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "http://127.0.0.1/private")],
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let image = descriptor::Image::parts("episodes", "12/abcdef_w.webp").unwrap();
    let service = Service::new();
    let target = url::Url::parse(&format!("http://{address}/image")).unwrap();
    let (a, b) = tokio::join!(
        service.fetch(image.clone(), Some(target.clone())),
        service.fetch(image.clone(), Some(target))
    );
    assert_eq!(a.unwrap().content_type, "image/webp");
    assert_eq!(b.unwrap().bytes.len(), 16);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let full = Service::new();
    full.records.lock().await.bytes = BYTES;
    let bounded = full
        .fetch(
            descriptor::Image::parts("episodes", "budget_w.webp").unwrap(),
            Some(url::Url::parse(&format!("http://{address}/image")).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(bounded.bytes.len(), 16);
    assert_eq!(full.records.lock().await.bytes, BYTES);
    assert!(full
        .records
        .lock()
        .await
        .entries
        .values()
        .next()
        .unwrap()
        .lock()
        .await
        .value
        .is_none());
    for path in ["html", "redirect", "large"] {
        let image = descriptor::Image::parts("episodes", &format!("{path}_w.webp")).unwrap();
        assert!(service
            .fetch(
                image,
                Some(url::Url::parse(&format!("http://{address}/{path}")).unwrap())
            )
            .await
            .is_err());
    }
    task.abort();
}

#[tokio::test]
async fn queued_images_wait_for_a_slot_and_local_deadlines_never_poison_the_cache() {
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = reads.clone();
    let routes = axum::Router::new().route(
        "/image",
        axum::routing::get(move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                b"RIFF\x10\0\0\0WEBPtest".to_vec()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let service = Arc::new(Service::new());
    let target = url::Url::parse(&format!("http://{address}/image")).unwrap();
    let held = service.limit.acquire_many(UPSTREAM as u32).await.unwrap();
    let queued = service.clone();
    let target_copy = target.clone();
    let first = descriptor::Image::parts("posters", "queued_m.webp").unwrap();
    let image_copy = first.clone();
    let worker = crate::test_support::spawn(async move { queued.fetch(image_copy, Some(target_copy)).await });
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(
        !worker.is_finished(),
        "queue capacity is backpressure, not an image failure"
    );
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(held);
    assert_eq!(worker.await.unwrap().unwrap().content_type, "image/webp");
    let held = service.limit.acquire_many(UPSTREAM as u32).await.unwrap();
    let second = descriptor::Image::parts("posters", "retry_m.webp").unwrap();
    let started = Instant::now();
    let result = service.fetch(second.clone(), Some(target.clone())).await;
    assert_eq!(result.err().unwrap().0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(started.elapsed() < Duration::from_secs(9));
    let entry = service.records.lock().await.entries[&second].clone();
    assert!(
        entry.lock().await.value.is_none(),
        "local timeout must not be negative cached"
    );
    drop(held);
    assert_eq!(
        service
            .fetch(second, Some(target))
            .await
            .unwrap()
            .content_type,
        "image/webp"
    );
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn gif_artwork_keeps_its_bytes_and_is_served_as_gif() {
    let routes = axum::Router::new()
        .route(
            "/gif",
            axum::routing::get(|| async { b"GIF89a\x01\x00\x01\x00\x80\x00\x00;\x00".to_vec() }),
        )
        .route(
            "/legacy",
            axum::routing::get(|| async { b"GIF87a\x01\x00\x01\x00;\x00\x00\x00".to_vec() }),
        )
        .route(
            "/not-an-image",
            axum::routing::get(|| async { b"<html>denied</html>".to_vec() }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let service = Service::new();
    for path in ["gif", "legacy"] {
        let image = descriptor::Image::parts("posters", "11/abc_m.gif").unwrap();
        let asset = service
            .fetch(
                image,
                Some(url::Url::parse(&format!("http://{address}/{path}")).unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(asset.content_type, "image/gif");
        assert!(asset.bytes.starts_with(b"GIF8"));
    }
    let image = descriptor::Image::parts("posters", "11/abc_w.gif").unwrap();
    assert!(service
        .fetch(
            image,
            Some(url::Url::parse(&format!("http://{address}/not-an-image")).unwrap())
        )
        .await
        .is_err());
    server.abort();
}

#[test]
fn signature_reads_the_type_from_the_bytes() {
    assert_eq!(signature(b"GIF89a\x01\x00"), Some("image/gif"));
    assert_eq!(signature(b"GIF87a\x01\x00"), Some("image/gif"));
    assert_eq!(signature(b"RIFF\x10\0\0\0WEBPtest"), Some("image/webp"));
    assert_eq!(signature(b"\x89PNG\r\n\x1a\n"), Some("image/png"));
    assert_eq!(signature(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
    assert_eq!(signature(b"GIF90a"), None);
    assert_eq!(signature(b"<html>"), None);
}

async fn slow_upstream(reads: Arc<std::sync::atomic::AtomicUsize>, delay: Duration) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let routes = axum::Router::new().route(
        "/*path",
        axum::routing::get(move || {
            let reads = reads.clone();
            async move {
                reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(delay).await;
                b"RIFF\x10\0\0\0WEBPtest".to_vec()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    (address, crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() }))
}

#[tokio::test]
async fn concurrent_requests_for_one_image_share_a_single_upstream_fetch() {
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (address, server) = slow_upstream(reads.clone(), Duration::from_millis(200)).await;
    let service = Arc::new(Service::new());
    let target = url::Url::parse(&format!("http://{address}/image")).unwrap();
    let image = descriptor::Image::parts("posters", "11/abc_m.webp").unwrap();
    let requests = (0..32).map(|_| {
        let (service, image, target) = (service.clone(), image.clone(), target.clone());
        crate::test_support::spawn(async move { service.fetch(image, Some(target)).await })
    }).collect::<Vec<_>>();
    for request in requests {
        assert_eq!(request.await.unwrap().unwrap().content_type, "image/webp");
    }
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn a_page_load_burst_of_unique_images_is_served_without_busy_errors() {
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (address, server) = slow_upstream(reads.clone(), Duration::from_millis(250)).await;
    let service = Arc::new(Service::new());
    service.records.lock().await.entries.extend((0..ENTRIES).map(|index| {
        (descriptor::Image::parts("posters", &format!("busy{index}_m.webp")).unwrap(), Default::default())
    }));
    let held = service.records.lock().await.entries.values().cloned().collect::<Vec<_>>();
    let started = Instant::now();
    let requests = (0..48).map(|index| {
        let service = service.clone();
        let target = url::Url::parse(&format!("http://{address}/{index}")).unwrap();
        let image = descriptor::Image::parts("posters", &format!("11/burst{index}_c.webp")).unwrap();
        crate::test_support::spawn(async move { service.fetch(image, Some(target)).await })
    }).collect::<Vec<_>>();
    for request in requests {
        assert_eq!(request.await.unwrap().unwrap().content_type, "image/webp");
    }
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 48);
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
    drop(held);
    server.abort();
}

#[tokio::test]
async fn one_saturated_host_leaves_upstream_slots_for_the_other() {
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (address, server) = slow_upstream(reads.clone(), Duration::ZERO).await;
    let service = Service::new();
    let simkl = service.hosts["simkl.in"].acquire_many(PER_HOST as u32).await.unwrap();
    let global = service.limit.acquire_many(PER_HOST as u32).await.unwrap();
    let poster = descriptor::Image::parts("posters", "11/abc_m.webp").unwrap();
    let target = url::Url::parse(&format!("http://{address}/poster")).unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(300), service.fetch(poster, Some(target))).await.is_err());
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    let logo = descriptor::Image::clearlogo("tt1234").unwrap();
    let target = url::Url::parse(&format!("http://{address}/logo")).unwrap();
    tokio::time::timeout(Duration::from_secs(2), service.fetch(logo, Some(target))).await.unwrap().err();
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    drop((simkl, global));
    server.abort();
}
