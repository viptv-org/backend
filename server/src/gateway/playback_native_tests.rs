use super::*;
use crate::{auth, auth_integration_tests::fixture, test_support::request};
use axum::{body::Body, http::Request};
use tower::ServiceExt;

#[tokio::test]
async fn default_native_admission_supports_phone_and_tv_with_two_grants_per_session() {
    for platform in ["android", "android_tv"] {
        for paired in [false, true] {
            let app = setup().await;
            if paired {
                app.db
                    .lock()
                    .unwrap()
                    .execute("UPDATE auth_sessions SET kind='device' WHERE id='s1'", [])
                    .unwrap();
            }
            let source = torrent(&app, Some(0));
            let input = |id: &str| {
                let mut input = body(&source, id);
                input["client"]["platform"] = json!(platform);
                input
            };
            let first = ready(&app, input("first_default")).await;
            ready(&app, input("second_default")).await;
            assert_eq!(
                request(
                    &app,
                    "member-token-1",
                    "POST",
                    "/api/playback",
                    input("third_default")
                )
                .await
                .1["error_code"],
                "playback_capacity"
            );
            request(
                &app,
                "member-token-1",
                "DELETE",
                &format!("/api/playback/{}", first["id"].as_str().unwrap()),
                Value::Null,
            )
            .await;
            ready(&app, input("after_release_default")).await;
        }
    }
}

#[tokio::test]
async fn android_tv_torrents_play_on_the_device_when_it_also_plays_http_directly() {
    for (platform, client) in [("android_tv", None), ("android", Some("android-tv/0.1.2589+b006f28"))] {
        let app = setup().await;
        let source = torrent(&app, Some(0));
        let mut input = body(&source, "tv_native_torrent");
        input["client"]["platform"] = json!(platform);
        input["client"]["can_play_direct"] = json!(true);
        input["prepare"] = json!(true);
        let mut post = Request::post("/api/playback")
            .header("authorization", "Bearer member-token-1")
            .header("content-type", "application/json");
        if let Some(client) = client {
            post = post.header("x-viptv-client", client);
        }
        let response = crate::router(app.clone())
            .oneshot(post.body(Body::from(input.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED, "{platform}");
        let bytes = axum::body::to_bytes(response.into_body(), 16384).await.unwrap();
        let prepared: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(prepared["plan"]["kind"], "native_torrent", "{platform}: {prepared}");
    }
}

#[tokio::test]
async fn default_native_admission_is_independent_for_other_accounts_and_sessions() {
    let app = setup().await;
    let first_source = torrent(&app, Some(0));
    ready(&app, body(&first_source, "account_one_first")).await;
    ready(&app, body(&first_source, "account_one_second")).await;
    app.db.lock().unwrap().execute_batch("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Second','two',1); INSERT INTO profile_owners VALUES(2,2,0); INSERT INTO auth_profiles VALUES(2,2); UPDATE auth_sessions SET profile_id=2 WHERE account_id=2; INSERT INTO addons(id,name,manifest_url,enabled,manifest,account_id) VALUES(2,'Second','https://second.fixture.invalid/manifest.json',1,'{}',2);").unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let second_lease = ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 2,
            role: "member".into(),
            profile_id: Some(2),
            session_id: Some("s2".into()),
        },
        session_id: Some("s2".into()),
    };
    let (cards, error) = app.clone().with_lease(second_lease).register(
        "addon:2",
        vec![json!({"infoHash":"0000000000000000000000000000000000000000", "fileIdx":0})],
        "movie",
    );
    assert!(error.is_none());
    let second_source = cards[0]["id"].as_str().unwrap();
    app.streams
        .lock()
        .unwrap()
        .get_mut(second_source)
        .unwrap()
        .exact_vod = Some(crate::app_state::ExactVod {
        title: "second_movie".into(),
        series: None,
        season: None,
        episode: None,
    });
    assert_eq!(
        request(
            &app,
            "member-token-2",
            "GET",
            "/api/playback-protocol",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    ready_as(
        &app,
        "member-token-2",
        body(second_source, "account_two_first"),
    )
    .await;
    ready_as(
        &app,
        "member-token-2",
        body(second_source, "account_two_second"),
    )
    .await;
    assert_eq!(
        request(
            &app,
            "member-token-2",
            "POST",
            "/api/playback",
            body(second_source, "account_two_third")
        )
        .await
        .1["error_code"],
        "playback_capacity"
    );
}

fn lease() -> ResourceLease {
    ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 1,
            role: "owner".into(),
            profile_id: Some(1),
            session_id: Some("s1".into()),
        },
        session_id: Some("s1".into()),
    }
}
fn torrent(app: &App, index: Option<u32>) -> String {
    app.db.lock().unwrap().execute("INSERT OR IGNORE INTO addons(id,name,manifest_url,enabled,manifest,account_id) VALUES(1,'Fixture','https://fixture.invalid/manifest.json',1,'{}',1)",[]).unwrap();
    crate::test_support::encrypt_fixture_sources(app);
    let mut input = json!({"infoHash":"0000000000000000000000000000000000000000"});
    if let Some(index) = index {
        input["fileIdx"] = json!(index);
    }
    let (cards, error) = app
        .clone()
        .with_lease(lease())
        .register("addon:1", vec![input], "series");
    assert!(error.is_none());
    let id = cards[0]["id"].as_str().unwrap().to_owned();
    app.streams.lock().unwrap().get_mut(&id).unwrap().exact_vod =
        Some(crate::app_state::ExactVod {
            title: "episode_fixture".into(),
            series: Some("series_fixture".into()),
            season: Some(1),
            episode: Some(2),
        });
    id
}
fn body(source: &str, id: &str) -> Value {
    json!({"request_id":id,"stream_id":source,"client":{"platform":"android_tv","can_play_direct":false,"max_width":1920,"max_height":1080,"video_codecs":["h264"],"audio_codecs":["aac"],"native_torrent":{"version":1,"network_policy":"public_dht_tcp_v1"}}})
}
async fn setup() -> App {
    let app = fixture();
    let (status, value) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/playback-protocol",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["native_torrent_versions"], json!([1]));
    app
}

fn runtime_body(source: &str, id: &str, platform: &str) -> Value {
    let mut request = body(source, id);
    request["client"]["platform"] = json!(platform);
    request["client"]["native_torrent"] =
        json!({"version":2,"network_policy":"public_discovery_verified_v2"});
    request
}

#[tokio::test]
async fn runtime_grants_support_local_platforms_automatic_selection_and_tracker_hints() {
    for platform in ["android", "android_tv", "desktop"] {
        let app = fixture();
        let (status, _) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/torrent-runtime-protocol",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let source = torrent(&app, None);
        app.streams
            .lock()
            .unwrap()
            .get_mut(&source)
            .unwrap()
            .discovery_trackers = vec!["udp://tracker.fixture.invalid:6969/announce".into()];
        let first = ready(&app, runtime_body(&source, "runtime_first", platform)).await;
        let grant = &first["delivery"]["grant"];
        assert_eq!(grant["version"], 2);
        assert!(grant["file_index"].is_null());
        assert_eq!(
            grant["trackers"],
            json!(["udp://tracker.fixture.invalid:6969/announce"])
        );
        assert!(first["delivery"].get("url").is_none());
        let id = first["id"].as_str().unwrap();
        let initial = grant["id"].clone();
        let (status, renewed) = request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id}/heartbeat"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{renewed}");
        assert_eq!(renewed["delivery"]["grant"]["id"], initial);
        assert_eq!(renewed["delivery"]["grant"]["trackers"], grant["trackers"]);
        let (status, _) = request(
            &app,
            "member-token-1",
            "DELETE",
            &format!("/api/playback/{id}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, released) = request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/playback/{id}"),
            Value::Null,
        )
        .await;
        assert!(released["delivery"].is_null());
    }
}

#[tokio::test]
async fn ready_native_heartbeat_logs_each_allowlisted_audio_codec_once() {
    use tracing::instrument::WithSubscriber;

    for runtime in [false, true] {
        let app = setup().await;
        let source = torrent(&app, Some(0));
        let input = if runtime {
            let (status, _) = request(
                &app, "member-token-1", "GET", "/api/torrent-runtime-protocol", Value::Null,
            ).await;
            assert_eq!(status, StatusCode::OK);
            runtime_body(&source, "native_audio", "android_tv")
        } else {
            body(&source, "native_audio")
        };
        let initial = ready(&app, input).await;
        let path = format!("/api/playback/{}/heartbeat", initial["id"].as_str().unwrap());
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
        let mut expected = Vec::new();
        for (body, new_codec) in [
            (Value::Null, None),
            (json!({"buffering":{"rebuffer_count":1}}), None),
            (json!({"buffering":{"audio_decoder":17}}), None),
            (json!({"buffering":{"audio_decoder":"c2.android.aac.decoder.fixture"}}), None),
            (json!({"buffering":{"audio_decoder":"ffmpegLavc60.3.100-ac3.fixture"}}), None),
            (json!({"buffering":{"audio_decoder":"ffmpegLavc60.3.101-ac3"}}), None),
            (json!({"buffering":{
                "audio_decoder":"c2.android.aac.decoder",
                "video_decoder":"fixture.video.decoder",
                "subtitle_failure":"FixtureException",
                "source_bitrate_kbps":12345,
                "fixture_source":"fixture_source_value"
            }}), Some("aac")),
            (Value::Null, None),
            (json!({"buffering":{"audio_decoder":"OMX.google.aac.decoder"}}), None),
            (json!({"buffering":{"audio_decoder":"c2.android.opus.decoder"}}), Some("opus")),
            (json!({"buffering":{"audio_decoder":"ffmpegLavc60.3.100-ac3"}}), Some("ac3")),
            (json!({"buffering":{"audio_decoder":"ffmpegLavc60.3.100-eac3"}}), Some("eac3")),
            (json!({"buffering":{"audio_decoder":"ffmpegLavc60.3.100-aac"}}), None),
        ].into_iter().chain(std::iter::repeat_n(
            (json!({"buffering":{"audio_decoder":"c2.android.aac.decoder"}}), None),
            24,
        )) {
            let (status, response) = request(&app, "member-token-1", "POST", &path, body)
                .with_subscriber(subscriber.clone())
                .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(response["status"], "ready");
            assert_eq!(response["delivery"]["grant"]["id"], initial["delivery"]["grant"]["id"]);

            expected.extend(new_codec);
            let logs = captured.text();
            let reported: Vec<_> = logs.lines()
                .filter(|line| line.contains("Native playback audio decoder reported"))
                .collect();
            assert_eq!(reported.len(), expected.len(), "unexpected native audio event count");
            for (line, codec) in reported.into_iter().zip(&expected) {
                assert!(line.ends_with(&format!(" audio_codec=\"{codec}\"")));
                for forbidden in [
                    "trace=", "session_tag", "device_tag", "grant_id", "c2.android", "fixture",
                    "source_bitrate_kbps", "rebuffer_count",
                ] {
                    assert!(!line.contains(forbidden), "unexpected field or fixture text: {forbidden}");
                }
            }
            for forbidden in [
                "Playback lease state", "c2.android.aac.decoder", "OMX.google.aac.decoder",
                "fixture.video.decoder", "FixtureException", "fixture_source_value", "ffmpegLavc",
            ] {
                assert!(!logs.contains(forbidden));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ready_native_heartbeat_does_not_enter_blocking_stdout_for_audio() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt, Layer};

    let (entered, wait_for_writer) = tokio::sync::oneshot::channel();
    let (release_writer, blocked) = std::sync::mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(Some((entered, blocked))));
    let writer_gate = gate.clone();
    let (ordinary, mut saw_ordinary) = tokio::sync::oneshot::channel();
    let ordinary = Arc::new(Mutex::new(Some(ordinary)));
    let stdout = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(move || {
            let gate = writer_gate.clone();
            let ordinary = ordinary.clone();
            StdoutProbe(move |line: &[u8]| {
                if line.windows(b"Fixture ordinary stdout".len()).any(|part| part == b"Fixture ordinary stdout") {
                    let _ = ordinary.lock().unwrap().take().unwrap().send(());
                }
                if line.windows(b"Native playback audio decoder reported".len()).any(|part| part == b"Native playback audio decoder reported") {
                    let (entered, blocked) = gate.lock().unwrap().take().unwrap();
                    let _ = entered.send(());
                    let _ = blocked.recv();
                }
            })
        })
        .with_filter(filter_fn(crate::stdout_event_enabled));
    let subscriber = tracing::Dispatch::new(tracing_subscriber::registry().with(stdout));
    tracing::dispatcher::with_default(&subscriber, || tracing::info!("Fixture ordinary stdout"));
    assert!(saw_ordinary.try_recv().is_ok());

    let app = setup().await;
    let source = torrent(&app, Some(0));
    let initial = ready(&app, body(&source, "native_audio_stdout")).await;
    let path = format!("/api/playback/{}/heartbeat", initial["id"].as_str().unwrap());
    let mut renewal = tokio::spawn(async move {
        request(&app, "member-token-1", "POST", &path,
            json!({"buffering":{"audio_decoder":"c2.android.aac.decoder"}})).await
    }.with_subscriber(subscriber));
    let result = tokio::select! {
        result = &mut renewal => Some(result.unwrap()),
        result = wait_for_writer => {
            assert!(result.is_ok());
            None
        }
    };
    drop(release_writer);
    let Some((status, renewed)) = result else {
        renewal.await.unwrap();
        panic!("native heartbeat entered a blocked stdout writer before returning");
    };
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renewed["status"], "ready");
    assert_eq!(renewed["delivery"]["grant"]["id"], initial["delivery"]["grant"]["id"]);
}

struct StdoutProbe<F>(F);

impl<F: FnMut(&[u8])> std::io::Write for StdoutProbe<F> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ready_native_heartbeat_drops_audio_when_otlp_queue_is_full() {
    use opentelemetry::logs::{Logger, LoggerProvider};
    use opentelemetry_sdk::logs::{
        BatchConfigBuilder, BatchLogProcessor, LogBatch, LogExporter, SdkLogger, SdkLoggerProvider,
    };
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::{filter::filter_fn, layer::{Context, SubscriberExt}, Layer};

    #[derive(Debug)]
    struct StalledExport {
        first: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
        exported: Arc<AtomicUsize>,
    }
    impl LogExporter for StalledExport {
        async fn export(&self, batch: LogBatch<'_>) -> opentelemetry_sdk::error::OTelSdkResult {
            let first = self.first.lock().unwrap().take();
            if let Some((started, release)) = first {
                let _ = started.send(());
                let _ = release.await;
            }
            self.exported.fetch_add(batch.iter().count(), Ordering::SeqCst);
            Ok(())
        }
    }

    struct AudioLogProbe {
        logger: SdkLogger,
        attempts: Arc<AtomicUsize>,
    }
    impl<S: tracing::Subscriber> Layer<S> for AudioLogProbe {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if !crate::stdout_event_enabled(event.metadata()) {
                self.attempts.fetch_add(1, Ordering::SeqCst);
                self.logger.emit(self.logger.create_log_record());
            }
        }
    }

    let (started, exporting) = oneshot::channel();
    let (release, stalled) = oneshot::channel();
    let exported = Arc::new(AtomicUsize::new(0));
    let attempts = Arc::new(AtomicUsize::new(0));
    let processor = BatchLogProcessor::builder(StalledExport {
        first: Mutex::new(Some((started, stalled))),
        exported: exported.clone(),
    }).with_batch_config(BatchConfigBuilder::default()
        .with_max_queue_size(1)
        .with_max_export_batch_size(1)
        .build()).build();
    let provider = SdkLoggerProvider::builder().with_log_processor(processor).build();
    let stdout = tracing_subscriber::fmt::layer()
        .with_writer(|| StdoutProbe(|line: &[u8]| {
            assert!(!String::from_utf8_lossy(line).contains("Native playback audio decoder reported"));
        }))
        .with_filter(filter_fn(crate::stdout_event_enabled));
    let subscriber = tracing::Dispatch::new(tracing_subscriber::registry().with(stdout).with(AudioLogProbe {
        logger: provider.logger("fixture-audio-queue"), attempts: attempts.clone(),
    }));

    let app = setup().await;
    let source = torrent(&app, Some(0));
    let initial = ready(&app, body(&source, "native_audio_full_queue")).await;
    let path = format!("/api/playback/{}/heartbeat", initial["id"].as_str().unwrap());
    let renew = |decoder| {
        let (app, path) = (app.clone(), path.clone());
        let grant = initial["delivery"]["grant"]["id"].clone();
        let request = tokio::spawn(async move {
            request(&app, "member-token-1", "POST", &path,
                json!({"buffering":{"audio_decoder":decoder}})).await
        }.with_subscriber(subscriber.clone()));
        async move {
            let (status, renewed) = tokio::time::timeout(Duration::from_secs(10), request)
                .await.expect("renewal must not wait for export").unwrap();
            assert_eq!(status, StatusCode::OK);
            assert_eq!(renewed["status"], "ready");
            assert_eq!(renewed["delivery"]["grant"]["id"], grant);
        }
    };
    renew("c2.android.aac.decoder").await;
    tokio::time::timeout(Duration::from_secs(10), exporting).await.unwrap().unwrap();
    renew("c2.android.opus.decoder").await;
    renew("ffmpegLavc60.3.100-ac3").await;
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(exported.load(Ordering::SeqCst), 0);

    release.send(()).unwrap();
    let flushed = provider.clone();
    tokio::task::spawn_blocking(move || flushed.force_flush().unwrap()).await.unwrap();
    assert_eq!(exported.load(Ordering::SeqCst), 2);
    renew("ffmpegLavc60.3.100-ac3").await;
    assert_eq!(attempts.load(Ordering::SeqCst), 3, "dropped codec must not retry");
    tokio::task::spawn_blocking(move || provider.shutdown().unwrap()).await.unwrap();
}

#[tokio::test]
async fn native_audio_otlp_export_omits_generated_and_caller_trace_ids() {
    use opentelemetry_proto::tonic::{
        collector::logs::v1::ExportLogsServiceRequest,
        common::v1::any_value::Value::StringValue,
        logs::v1::LogRecord,
    };
    use prost::Message;

    async fn collect(
        State(records): State<Arc<Mutex<Vec<LogRecord>>>>,
        body: axum::body::Bytes,
    ) -> StatusCode {
        let batch = ExportLogsServiceRequest::decode(body).expect("fixture OTLP log batch");
        records.lock().unwrap().extend(batch.resource_logs.into_iter()
            .flat_map(|resource| resource.scope_logs)
            .flat_map(|scope| scope.log_records));
        StatusCode::OK
    }

    let records = Arc::new(Mutex::new(Vec::new()));
    let collector = axum::Router::new()
        .route("/v1/logs", axum::routing::post(collect))
        .fallback(|| async { StatusCode::OK })
        .with_state(records.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, collector).await.unwrap() });
    let (_, module) = module_path!().split_once("::").unwrap();
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", &format!("{module}::native_audio_otlp_fixture")])
        .env_clear()
        .env("OBSERVABILITY_ENABLED", "true")
        .env("OBSERVABILITY_OTLP_ENDPOINT", endpoint)
        .env("OBSERVABILITY_OTLP_AUTHORIZATION", "synthetic-fixture")
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(30), child).await.unwrap().unwrap();
    server.abort();
    assert!(output.status.success(), "synthetic exporter subprocess failed");

    let records = records.lock().unwrap();
    let mut codecs = Vec::new();
    let mut ordinary_traces = Vec::new();
    for record in records.iter() {
        match record.body.as_ref().and_then(|body| body.value.as_ref()) {
            Some(StringValue(message)) if message == "Native playback audio decoder reported" => {
                assert!(record.trace_id.is_empty(), "native OTLP log inherited a trace ID");
                assert!(record.span_id.is_empty(), "native OTLP log inherited a span ID");
                for attr in &record.attributes {
                    match attr.key.as_str() {
                        "audio_codec" => match attr.value.as_ref().and_then(|value| value.value.as_ref()) {
                            Some(StringValue(codec)) => codecs.push(codec.as_str()),
                            _ => panic!("missing audio codec label"),
                        },
                        "log.target" | "log.level" => {},
                        _ => panic!("unexpected native OTLP attribute"),
                    }
                }
            }
            Some(StringValue(message)) if message == "Fixture request telemetry" => {
                assert_eq!(record.trace_id.len(), 16);
                assert_eq!(record.span_id.len(), 8);
                ordinary_traces.push(record.trace_id.as_slice());
            }
            _ => {},
        }
    }
    codecs.sort_unstable();
    assert_eq!(codecs, ["aac", "opus"]);
    assert_eq!(ordinary_traces.len(), 2);
    assert_eq!(ordinary_traces.iter().filter(|id| **id == [1; 16]).count(), 1);
}

#[tokio::test]
#[ignore = "launched by the local OTLP collector regression with isolated configuration"]
async fn native_audio_otlp_fixture() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt, Layer};

    let endpoint = reqwest::Url::parse(&std::env::var("OBSERVABILITY_OTLP_ENDPOINT").unwrap()).unwrap();
    assert_eq!(endpoint.scheme(), "http");
    assert_eq!(endpoint.host_str(), Some("127.0.0.1"));
    let dir = tempfile::tempdir().unwrap();
    let telemetry = service_telemetry::Telemetry::initialize(
        service_telemetry::Service::Api, dir.path().join("budget.json"),
    ).await.unwrap();
    let stdout = tracing_subscriber::fmt::layer().with_writer(std::io::sink)
        .with_filter(filter_fn(crate::stdout_event_enabled));
    let subscriber = tracing::Dispatch::new(tracing_subscriber::registry()
        .with(stdout)
        .with(telemetry.log_layer().unwrap()));
    let app = setup().await;
    let source = torrent(&app, Some(0));
    let initial = ready(&app, body(&source, "native_audio_otlp")).await;
    let path = format!("/api/playback/{}/heartbeat", initial["id"].as_str().unwrap());
    let router = crate::router(app)
        .layer(axum::middleware::from_fn(|request: Request<Body>, next: axum::middleware::Next| async {
            let response = next.run(request).await;
            tracing::info!("Fixture request telemetry");
            response
        }))
        .layer(axum::middleware::from_fn_with_state(
            telemetry.clone(), service_telemetry::middleware::observe,
        ));
    for (decoder, parent) in [
        ("c2.android.aac.decoder", Some("00-01010101010101010101010101010101-0202020202020202-01")),
        ("c2.android.opus.decoder", None),
    ] {
        let mut request = Request::post(&path)
            .header("authorization", "Bearer member-token-1")
            .header("content-type", "application/json");
        if let Some(parent) = parent {
            request = request.header("traceparent", parent);
        }
        let payload = json!({"buffering":{"audio_decoder":decoder}});
        let response = router.clone().oneshot(request.body(Body::from(payload.to_string())).unwrap())
            .with_subscriber(subscriber.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    telemetry.shutdown().await;
}

#[tokio::test]
async fn runtime_request_never_substitutes_gateway_delivery() {
    let app = setup().await;
    let source = torrent(&app, None);
    let (status, value) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        runtime_body(&source, "runtime_unnegotiated", "desktop"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_ACCEPTABLE, "{value}");
    assert_eq!(value["error_code"], "source_format_unsupported");
    request(
        &app,
        "member-token-1",
        "GET",
        "/api/torrent-runtime-protocol",
        Value::Null,
    )
    .await;
    let mut forced = runtime_body(&source, "runtime_forced", "android");
    forced["force_gateway"] = json!(true);
    let (_, value) = request(&app, "member-token-1", "POST", "/api/playback", forced).await;
    assert_eq!(value["error_code"], "invalid_playback_request");
    let (status, _) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        runtime_body(&source, "runtime_web", "web"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
async fn ready(app: &App, input: Value) -> Value {
    ready_as(app, "member-token-1", input).await
}
async fn ready_as(app: &App, token: &str, input: Value) -> Value {
    let (status, value) = request(app, token, "POST", "/api/playback", input).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    let id = value["id"].as_str().unwrap();
    for _ in 0..100 {
        let (_, value) = request(
            app,
            token,
            "GET",
            &format!("/api/playback/{id}"),
            Value::Null,
        )
        .await;
        if value["status"] != "starting" {
            assert_eq!(value["status"], "ready", "{value}");
            return value;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("native did not settle")
}
#[tokio::test]
async fn native_grants_are_exact_independent_transient_and_poll_never_renews() {
    let app = setup().await;
    let source = torrent(&app, Some(7));
    let first = ready(&app, body(&source, "first")).await;
    let wire_start: Start = serde_json::from_value(body(&source,"first")).unwrap();
    let context=json!({"origin":"https://viptv.fixture.invalid","scope":"compatibility","generation":1,"qualified":true,"negotiated":true,"vod":true,"request":core_request(&wire_start).unwrap_or_else(|_|panic!("valid native request"))});
    let bridge=viptv_core::native_torrent::NativeTorrentBridge::new(context.to_string()).unwrap();
    let observation=json!({"scope":"compatibility","generation":1,"sequence":1,"operation":"start","receivedAtMillis":1000,"roundTripMillis":1,"uncertaintyMillis":0,"maxUncertaintyMillis":1000,"trustedWallUpperUnixMillis":crate::util::now()*1000,"suspendAware":true});
    assert!(bridge.accept(200,first.to_string(),observation.to_string()).is_ok(),"the existing strict native consumer must accept the producer envelope");
    let second = ready(&app, body(&source, "second")).await;
    assert_eq!(first["delivery"]["grant"]["file_index"], 7);
    assert_ne!(
        first["delivery"]["grant"]["id"],
        second["delivery"]["grant"]["id"]
    );
    assert!(first["delivery"].get("url").is_none());
    let id = first["id"].as_str().unwrap();
    let initial_expiry = first["expires_at"].clone();
    let (_, polled) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(polled["expires_at"], initial_expiry);
    let (status, retry) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "first"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        retry["delivery"]["grant"]["id"],
        first["delivery"]["grant"]["id"]
    );
    let (_, cancelled) = request(
        &app,
        "member-token-1",
        "DELETE",
        "/api/playback-requests/first",
        Value::Null,
    )
    .await;
    assert_eq!(cancelled, json!({"ok":true}));
    let (_, retired) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(retired["status"], "released");
    assert!(retired["delivery"].is_null());
    assert!(!retired.to_string().contains("magnet:"));
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/playback/{}", second["id"].as_str().unwrap()),
            Value::Null
        )
        .await
        .1["status"],
        "ready"
    );
    assert_ne!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "first")
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
}
#[tokio::test]
async fn native_negotiation_exact_selection_and_server_owned_controls_gate_admission() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    for (field, value) in [
        ("force_gateway", json!(true)),
        ("conversion", json!("audio")),
        ("audio_track", json!(1)),
        ("subtitle_track", json!(2)),
        ("audio_language", json!("fr")),
        ("subtitles_off", json!(true)),
    ] {
        let mut input = body(&source, field);
        input[field] = value;
        assert_eq!(
            request(&app, "member-token-1", "POST", "/api/playback", input)
                .await
                .1["error_code"],
            match field {
                "audio_language" | "subtitles_off" => "source_format_unsupported",
                _ => "invalid_playback_request",
            }
        );
    }
    let missing = torrent(&app, None);
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&missing, "missing")
        )
        .await
        .1["error_code"],
        "source_format_unsupported"
    );
    let mut preferred = body(&source, "preferred");
    preferred["preferred_audio_language"] = json!("fr");
    assert_eq!(
        ready(&app, preferred).await["delivery"]["preferences"]["audio_language"],
        "fr"
    );
    app.gateway_playbacks.negotiated.lock().unwrap().clear();
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "unnegotiated")
        )
        .await
        .1["error_code"],
        "source_format_unsupported"
    );
}
#[tokio::test]
async fn conflicting_retries_and_other_scopes_cannot_change_source_file_or_transport() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    let other = torrent(&app, Some(1));
    let first = ready(&app, body(&source, "bound")).await;
    let mut forced = body(&source, "bound");
    forced["force_gateway"] = json!(true);
    for (input, status_code, expected) in [
        (body(&other, "bound"), StatusCode::CONFLICT, "playback_conflict"),
        (forced, StatusCode::BAD_REQUEST, "invalid_playback_request"),
    ] {
        let (status, value) =
            request(&app, "member-token-1", "POST", "/api/playback", input).await;
        assert_eq!(status, status_code);
        assert_eq!(value["error_code"], expected);
    }
    assert_eq!(
        request(
            &app,
            "member-token-2",
            "DELETE",
            "/api/playback-requests/bound",
            Value::Null
        )
        .await
        .1,
        json!({"ok":true})
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/playback/{}", first["id"].as_str().unwrap()),
            Value::Null
        )
        .await
        .1["status"],
        "ready"
    );
}
#[tokio::test]
async fn same_session_different_profile_cancellation_does_not_mutate_existing_authority() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    ready(&app, body(&source, "profile-bound")).await;
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Other','fixture-two',1)", []).unwrap();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,1,0)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO auth_profiles VALUES(1,2)", [])
            .unwrap();
        db.execute("UPDATE auth_sessions SET profile_id=2 WHERE id='s1'", [])
            .unwrap();
    }
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/playback-requests/profile-bound",
            Value::Null
        )
        .await
        .1,
        json!({"ok":true})
    );
    let cancelled: bool = app.db.lock().unwrap().query_row("SELECT cancelled FROM playback_request_authority WHERE session_id='s1' AND request_id='profile-bound'",[],|r|r.get(0)).unwrap();
    assert!(!cancelled);
}
#[tokio::test]
async fn cancellation_races_admission_and_survives_entry_retirement_and_registry_restart() {
    let mut app = setup().await;
    let source = torrent(&app, Some(0));
    for index in 0..20 {
        let id = format!("race{index}");
        let cancellation_path = format!("/api/playback-requests/{id}");
        let (_, cancelled) = tokio::join!(
            request(
                &app,
                "member-token-1",
                "POST",
                "/api/playback",
                body(&source, &id)
            ),
            request(
                &app,
                "member-token-1",
                "DELETE",
                &cancellation_path,
                Value::Null
            )
        );
        assert_eq!(cancelled.1, json!({"ok":true}));
        assert_ne!(
            request(
                &app,
                "member-token-1",
                "POST",
                "/api/playback",
                body(&source, &id)
            )
            .await
            .0,
            StatusCode::ACCEPTED
        );
    }
    app.gateway_playbacks = Registry::new(app.db.clone());
    assert_ne!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "race0")
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/playback-requests/race0",
            Value::Null
        )
        .await
        .1,
        json!({"ok":true})
    );
}
#[tokio::test]
async fn quota_exhaustion_keeps_tombstones_and_refuses_admission() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    {
        let db = app.db.lock().unwrap();
        let transaction = db.unchecked_transaction().unwrap();
        for index in 0..REQUEST_QUOTA {
            transaction.execute("INSERT INTO playback_request_authority(session_id,request_id,scope,cancelled) VALUES('s1',?1,'scope',1)",[format!("cancelled{index}")]).unwrap();
        }
        transaction.commit().unwrap();
    }
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "capacity")
        )
        .await
        .1["error_code"],
        "playback_capacity"
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/playback-requests/cancelled0",
            Value::Null
        )
        .await
        .1,
        json!({"ok":true})
    );
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM playback_request_authority WHERE cancelled=1",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        REQUEST_QUOTA
    );
}
#[tokio::test]
async fn native_poll_and_heartbeat_revalidate_producer_and_terminal_responses_have_no_input() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    let first = ready(&app, body(&source, "revoke")).await;
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE addons SET enabled=0 WHERE id=1", [])
        .unwrap();
    let (_, value) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{}", first["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(value["status"], "expired");
    assert!(value["delivery"].is_null());
    assert!(!value.to_string().contains("magnet:"));
}
#[tokio::test]
async fn extension_rejects_null_duplicates_wrong_platform_and_oversized_or_encoded_bodies() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    let valid = body(&source, "schema").to_string();
    let cases = [
        valid.replace("\"version\":1", "\"version\":1,\"version\":1"),
        valid.replace("\"version\":1", "\"version\":1.0"),
        valid.replace("android_tv", "web"),
        valid.replace("public_dht_tcp_v1", "unknown"),
    ];
    for input in cases {
        let response = crate::router(app.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/playback")
                    .header("authorization", "Bearer member-token-1")
                    .header("content-type", "application/json")
                    .body(Body::from(input))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let mut null = body(&source, "null");
    null["client"]["native_torrent"] = Value::Null;
    assert_eq!(
        request(&app, "member-token-1", "POST", "/api/playback", null)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    for (input, encoding) in [("x".repeat(16385), "identity"), (valid, "gzip")] {
        let response = crate::router(app.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/playback")
                    .header("authorization", "Bearer member-token-1")
                    .header("content-type", "application/json")
                    .header("content-encoding", encoding)
                    .body(Body::from(input))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn native_renewal_is_immutable_and_expired_authority_cannot_be_revived() {
    let app = setup().await;
    let source = torrent(&app, Some(2));
    let first = ready(&app, body(&source, "clock")).await;
    let id = first["id"].as_str().unwrap();
    let (status, refused) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["error_code"], "invalid_playback_request");
    let (status, reported) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        json!({"buffering": {"rebuffer_count": 1, "buffered_ahead_seconds": 4.0}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reported}");
    let (status, renewed) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let grant = &renewed["delivery"]["grant"];
    for field in ["id", "info_hash", "file_index", "network_policy", "input"] {
        assert_eq!(grant[field], first["delivery"]["grant"][field]);
    }
    assert_eq!(grant["expires_at"], renewed["expires_at"]);
    assert!(grant["expires_at"].as_u64().unwrap() - grant["server_time"].as_u64().unwrap() <= 60);
    {
        let entry = app
            .gateway_playbacks
            .snapshot(id, &lease())
            .unwrap_or_else(|_| panic!("playback fixture missing"));
        entry.state.lock().unwrap().touched = Instant::now() - Duration::from_secs(61);
    }
    assert_ne!(
        request(
            &app,
            "member-token-1",
            "POST",
            &format!("/api/playback/{id}/heartbeat"),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, terminal) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(terminal["status"], "expired");
    assert!(terminal["delivery"].is_null());
    for _ in 0..2 {
        assert_eq!(
            request(
                &app,
                "member-token-1",
                "DELETE",
                &format!("/api/playback/{id}"),
                Value::Null
            )
            .await
            .1,
            json!({"ok":true})
        );
    }
}

#[tokio::test]
async fn exact_episode_proof_requires_explicit_context_and_survives_discovery_without_source_io() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    app.streams
        .lock()
        .unwrap()
        .get_mut(&source)
        .unwrap()
        .exact_vod = None;
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/playback",
            body(&source, "inexact")
        )
        .await
        .1["error_code"],
        "source_format_unsupported"
    );
    let scoped = app.clone().with_lease(lease());
    let (cards,error)=scoped.register("addon:1",vec![json!({"url":"https://source.fixture.invalid/exact.torrent","infoHash":"0000000000000000000000000000000000000000","fileIdx":3})],"series");
    assert!(error.is_none());
    assert_eq!(cards.len(), 1);
    let id = cards[0]["id"].as_str().unwrap();
    assert_eq!(
        app.streams
            .lock()
            .unwrap()
            .get(id)
            .unwrap()
            .info_hash
            .as_deref(),
        Some("0000000000000000000000000000000000000000")
    );
    assert!(!cards[0].to_string().contains("exact.torrent"));
    assert!(!cards[0]
        .to_string()
        .contains("0000000000000000000000000000000000000000"));
}

#[tokio::test]
async fn children_negotiate_cancel_and_keep_duplicate_validation_while_title_policy_rechecks() {
    let app = setup().await;
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(1,1,12)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,updated_at) VALUES(1,'series','series_fixture','series_fixture',?1,7,0)",
            [json!({"id":"series_fixture","videos":[{"id":"episode_fixture","season":1,"episode":2}]}).to_string()]).unwrap();
        db.execute("INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,updated_at) VALUES(1,'series','episode_fixture','series_fixture',?1,7,0)",
            [json!({"id":"episode_fixture","season":1,"episode":2}).to_string()]).unwrap();
    }
    let (status, protocol) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/playback-protocol",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(protocol["native_torrent_versions"], json!([1]));
    let source = torrent(&app, Some(0));
    let duplicated = body(&source, "duplicate_child")
        .to_string()
        .replace("\"version\":1", "\"version\":1,\"version\":1");
    let response = crate::router(app.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/playback")
                .header("authorization", "Bearer member-token-1")
                .header("content-type", "application/json")
                .body(Body::from(duplicated))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let first = ready(&app, body(&source, "child")).await;
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/playback-requests/absent_child",
            Value::Null
        )
        .await
        .1,
        json!({"ok":true})
    );
    let sweeps = app.gateway_playbacks.pause_sweeps().await;
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE kids_media SET age=18 WHERE id='episode_fixture'",
            [],
        )
        .unwrap();
    let (status, refused) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("/api/playback/{}", first["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    drop(sweeps);
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!refused.to_string().contains("magnet:"));
}

#[tokio::test]
async fn starting_heartbeat_renews_authority_without_exposing_private_input() {
    use tracing::instrument::WithSubscriber;

    let app = setup().await;
    let source = torrent(&app, Some(0));
    let first = ready(&app, body(&source, "preparing")).await;
    let id = first["id"].as_str().unwrap();
    let entry = app
        .gateway_playbacks
        .snapshot(id, &lease())
        .unwrap_or_else(|_| panic!("playback fixture missing"));
    {
        let mut state = entry.state.lock().unwrap();
        state.status = "starting";
        state.native.as_mut().unwrap().grant = None;
        state.native.as_mut().unwrap().expires_at = util::now() as u64 + 25;
    }
    let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::INFO);
    let (status, renewed) = request(
        &app,
        "member-token-1",
        "POST",
        &format!("/api/playback/{id}/heartbeat"),
        json!({"buffering": {
            "rebuffer_count": 3, "rebuffer_ms": 1200, "buffered_ahead_seconds": 2.5,
            "throughput_kbps": 1234, "source_bitrate_kbps": 1000, "dropped_frames": 7,
            "video_decoder": "Fixture.Video", "audio_decoder": "c2.android.aac.decoder",
            "subtitle_failure": "FixtureException"
        }}),
    )
    .with_subscriber(subscriber)
    .await;
    let logs = captured.text();
    let lease_log = logs.lines().find(|line| line.contains("Playback lease state")).unwrap();
    for counter in [
        "rebuffer_count=3", "rebuffer_ms=1200", "buffered_ahead_seconds=2.5",
        "throughput_kbps=1234", "source_bitrate_kbps=1000", "dropped_frames=7",
    ] {
        assert!(lease_log.contains(counter), "buffering counter missing: {counter}");
    }
    for forbidden in [
        "Fixture.Video", "c2.android.aac.decoder", "FixtureException", "Native playback audio decoder reported",
    ] {
        assert!(!logs.contains(forbidden));
    }
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renewed["status"], "starting");
    assert!(renewed["delivery"].is_null());
    assert!(renewed["expires_at"].as_u64().unwrap() > util::now() as u64 + 25);
    assert_eq!(renewed["renew_after_seconds"], 20);
}
#[tokio::test]
async fn failed_private_metainfo_preparation_settles_without_input_or_gateway_fallback() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    app.streams.lock().unwrap().get_mut(&source).unwrap().url =
        "http://127.0.0.1/private.torrent".into();
    let (status, admitted) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/playback",
        body(&source, "bad-metainfo"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = admitted["id"].as_str().unwrap();
    for _ in 0..100 {
        let (_, settled) = request(
            &app,
            "member-token-1",
            "GET",
            &format!("/api/playback/{id}"),
            Value::Null,
        )
        .await;
        if settled["status"] != "starting" {
            assert_eq!(settled["status"], "failed");
            assert_eq!(settled["error_code"], "native_metainfo_invalid");
            assert!(settled["delivery"].is_null());
            assert!(!settled.to_string().contains("private.torrent"));
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("metainfo preparation did not settle");
}

#[tokio::test]
async fn never_subtitle_mode_keeps_native_torrent_admission() {
    let app = setup().await;
    let source = torrent(&app, Some(0));
    let (_, defaults) = request(&app, "member-token-1", "GET", "/api/profiles/1/preferences", Value::Null).await;
    let mut preferences = defaults["preferences"].clone();
    preferences["subtitle_mode"] = json!("never");
    let (status, saved) = request(&app, "member-token-1", "PUT", "/api/profiles/1/preferences", json!({"revision":0,"preferences":preferences})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let native = ready(&app, body(&source, "never_native")).await;
    assert!(native["delivery"]["grant"]["id"].is_string(), "{native}");
}
async fn native_playback_ended_by(change: fn(&App), sweeper: bool) -> Vec<(StatusCode, Value, Value)> {
    let app = setup().await;
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(1,1,12)", []).unwrap();
        db.execute("INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,updated_at) VALUES(1,'series','series_fixture','series_fixture',?1,7,0)",
            [json!({"id":"series_fixture","videos":[{"id":"episode_fixture","season":1,"episode":2}]}).to_string()]).unwrap();
        db.execute("INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,updated_at) VALUES(1,'series','episode_fixture','series_fixture',?1,7,0)",
            [json!({"id":"episode_fixture","season":1,"episode":2}).to_string()]).unwrap();
    }
    let source = torrent(&app, Some(0));
    let id = ready(&app, body(&source, "ended")).await["id"].as_str().unwrap().to_owned();
    let sweeps = if sweeper { None } else { Some(app.gateway_playbacks.pause_sweeps().await) };
    change(&app);
    if sweeper {
        app.gateway_playbacks.swept(&id).await;
    }
    let path = format!("/api/playback/{id}");
    let heartbeat = request(&app, "member-token-1", "POST", &format!("{path}/heartbeat"), Value::Null).await;
    let poll = request(&app, "member-token-1", "GET", &path, Value::Null).await;
    drop(sweeps);
    [heartbeat, poll]
        .into_iter()
        .map(|(status, value)| (status, value["status"].clone(), value["error_code"].clone()))
        .collect()
}
#[tokio::test]
async fn native_playback_ended_by_the_sweeper_reports_the_request_path_reason() {
    let block_for_kids: fn(&App) = |app| {
        app.db.lock().unwrap().execute("UPDATE kids_media SET age=18 WHERE id='episode_fixture'", []).unwrap();
    };
    let revoke_source: fn(&App) = |app| {
        app.db.lock().unwrap().execute("UPDATE addons SET enabled=0 WHERE id=1", []).unwrap();
    };
    for (change, status) in [(block_for_kids, StatusCode::FORBIDDEN), (revoke_source, StatusCode::NOT_FOUND)] {
        let requested = native_playback_ended_by(change, false).await;
        assert_eq!(requested[0].0, status, "{requested:?}");
        assert_eq!(native_playback_ended_by(change, true).await, requested);
    }
}
