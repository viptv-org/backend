use crate::{auth_integration_tests::fixture,test_support::request,*};
#[tokio::test]
async fn sdk_configuration_is_profile_private_vault_backed_and_revision_fenced(){
    let app=fixture();
    let (status,schemas)=request(&app,"member-token-1","GET","/api/profiles/1/source-integrations",json!({})).await;assert_eq!(status,StatusCode::OK);assert_eq!(schemas["schemas"][0]["runtime_enabled"],cfg!(feature="vsources-runtime"));
    let config=json!({"revision":0,"plugin_id":"vsources","configuration":{"tmdb_api_key":"fixture-write-only-key"}});
    let (status,public)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",config.clone()).await;
    if !cfg!(feature="vsources-runtime"){assert_eq!(status,StatusCode::SERVICE_UNAVAILABLE);return;}
    assert_eq!(status,StatusCode::OK,"{public}");assert!(!public.to_string().contains("fixture-write-only-key"));
    let (status,schemas)=request(&app,"member-token-1","GET","/api/profiles/1/source-integrations",json!({})).await;assert_eq!(status,StatusCode::OK);assert_eq!(schemas["schemas"][0]["state"],"Ready");let id=schemas["schemas"][0]["connection_id"].as_str().unwrap();
    let secret:String=app.db.lock().unwrap().query_row("SELECT secret FROM engine_source_integrations LIMIT 1",[],|r|r.get(0)).unwrap();assert!(!secret.contains("fixture-write-only-key"));
    assert_eq!(request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",config).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&app,"member-token-2","GET","/api/profiles/1/source-integrations",json!({})).await.0,StatusCode::FORBIDDEN);
    let before=crate::sources::source_configuration(&app.db.lock().unwrap(),id).unwrap();let (status,_)=request(&app,"member-token-1","DELETE",&format!("/api/profiles/1/source-integrations/{id}?revision=1"),json!({})).await;assert_eq!(status,StatusCode::OK);assert!(before.is_some());assert!(crate::sources::source_configuration(&app.db.lock().unwrap(),id).unwrap().is_none());
}
#[cfg(feature="vsources-runtime")]
#[tokio::test]
#[ignore="requires explicitly injected owned TMDB credential and real public metadata/source providers"]
async fn real_sdk_api_uses_selected_metadata_and_opaque_incremental_grants(){
 let app=fixture();let(status,addon)=request(&app,"member-token-1","POST","/api/addons",json!({"manifest_url":"https://v3-cinemeta.strem.io/manifest.json"})).await;assert_eq!(status,StatusCode::OK,"Public metadata registration failed");let addon_id=addon["id"].as_i64().unwrap();
 let (status,_)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",json!({"revision":0,"plugin_id":"vsources","configuration":{"tmdb_api_key":std::env::var("VIPTV_QA_TMDB_KEY").unwrap()}})).await;assert_eq!(status,StatusCode::OK);
 let(_,schemas)=request(&app,"member-token-1","GET","/api/profiles/1/source-integrations",Value::Null).await;let sdk_id=schemas["schemas"][0]["connection_id"].as_str().unwrap();
 let(status,_)=request(&app,"member-token-1","PUT","/api/profiles/1/integrations",json!({"revision":1,"browsing_plugin":"stremio","assignments":[{"connection_id":format!("addon:{addon_id}"),"enabled":["Metadata"]},{"connection_id":sdk_id,"enabled":["Sources"]}]})).await;assert_eq!(status,StatusCode::OK);
 let(status,detail)=request(&app,"member-token-1","GET","/api/meta/movie/tt1375666",Value::Null).await;assert_eq!(status,StatusCode::OK,"Selected public metadata lookup failed");let mut hint=detail["item"].clone();hint["identity"]["ids"]=json!([{"namespace":"tmdb","value":"1"}]);
 let(status,job)=request(&app,"member-token-1","POST","/api/streams",json!({"type":"movie","id":"tt1375666","card":hint,"only_addons":true})).await;assert_eq!(status,StatusCode::OK);let id=job["id"].as_str().unwrap();let start=Instant::now();
 let grant=loop{let(status,poll)=request(&app,"member-token-1","GET",&format!("/api/streams/{id}?wait_ms=10000"),Value::Null).await;assert_eq!(status,StatusCode::OK);if let Some(grant)=poll["events"].as_array().and_then(|events|events.iter().find_map(|event|event["streams"][0]["id"].as_str())){assert!(!poll.to_string().contains("https://"));break grant.to_string();}assert!(start.elapsed().as_secs()<55 && poll["done"]!=true,"No SDK grant qualified");};
 let(status,_)=request(&app,"member-token-1","DELETE",&format!("/api/streams/{id}"),Value::Null).await;assert_eq!(status,StatusCode::OK);assert!(app.streams.lock().unwrap().contains_key(&grant));println!("Real SDK API opaque source grant qualified; selected metadata verified; cancel preserves grant; elapsed_seconds={}",start.elapsed().as_secs());
}
#[cfg(feature="vsources-runtime")]
async fn tmdb_fixture()->(App,std::sync::Arc<std::sync::Mutex<Vec<String>>>){
    let keys=std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen=keys.clone();
    let router=axum::Router::new().route("/3/configuration",axum::routing::get(move|axum::extract::Query(query):axum::extract::Query<std::collections::HashMap<String,String>>|{
        let seen=seen.clone();
        async move{
            let key=query.get("api_key").cloned().unwrap_or_default();
            seen.lock().unwrap().push(key.clone());
            match key.as_str(){"accepted-key"=>StatusCode::OK,"flaky-key"=>StatusCode::SERVICE_UNAVAILABLE,_=>StatusCode::UNAUTHORIZED}
        }
    }));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address=listener.local_addr().unwrap();
    crate::test_support::spawn(async move{axum::serve(listener,router).await.unwrap()});
    let mut app=fixture();
    app.tmdb_keys=std::sync::Arc::new(super::source_integrations::TmdbKeys::new(Some(format!("http://{address}/3"))).unwrap());
    (app,keys)
}
#[cfg(feature="vsources-runtime")]
fn vsources_save(key:&str)->Value{json!({"revision":0,"plugin_id":"vsources","configuration":{"tmdb_api_key":key}})}
#[cfg(feature="vsources-runtime")]
#[tokio::test]
async fn saving_vsources_rejects_a_key_tmdb_refuses_and_keeps_nothing(){
    let (app,keys)=tmdb_fixture().await;
    let (status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",vsources_save("rejected-key")).await;
    assert_eq!(status,StatusCode::UNPROCESSABLE_ENTITY,"{body}");
    assert_eq!(body["error_code"],"tmdb_key_rejected");
    assert_eq!(body["error"],"TMDB rejected this API key. Check the key and try again.");
    assert!(!body.to_string().contains("rejected-key"));
    let saved:i64=app.db.lock().unwrap().query_row("SELECT COUNT(*) FROM engine_source_integrations",[],|r|r.get(0)).unwrap();
    assert_eq!(saved,0);
    let (status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",vsources_save(" accepted-key ")).await;
    assert_eq!(status,StatusCode::OK,"{body}");
    assert_eq!(*keys.lock().unwrap(),vec!["rejected-key".to_string(),"accepted-key".to_string()]);
}
#[cfg(feature="vsources-runtime")]
#[tokio::test]
async fn saving_vsources_reports_tmdb_outages_without_logging_the_key(){
    use tracing::instrument::WithSubscriber;
    let (app,_)=tmdb_fixture().await;
    let (dispatch,logs)=crate::test_support::capture_logs(tracing::Level::WARN);
    let (status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",vsources_save("flaky-key")).with_subscriber(dispatch.clone()).await;
    assert_eq!(status,StatusCode::BAD_GATEWAY,"{body}");
    assert_eq!(body["error_code"],"tmdb_unavailable");
    let mut offline=fixture();
    offline.tmdb_keys=std::sync::Arc::new(super::source_integrations::TmdbKeys::new(Some("http://127.0.0.1:1/3".into())).unwrap());
    let (status,body)=request(&offline,"member-token-1","PUT","/api/profiles/1/source-integrations",vsources_save("offline-key")).with_subscriber(dispatch).await;
    assert_eq!(status,StatusCode::BAD_GATEWAY,"{body}");
    assert_eq!(body["error_code"],"tmdb_unavailable");
    let logs=logs.text();
    assert!(logs.contains("TMDB key check"),"{logs}");
    assert!(!logs.contains("flaky-key")&&!logs.contains("offline-key"),"{logs}");
}
#[cfg(feature="vsources-runtime")]
#[tokio::test]
async fn discovery_reports_vsources_that_cannot_run_instead_of_dropping_them(){
    let app=fixture();
    let (status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",vsources_save("fixture-sdk-key")).await;
    assert_eq!(status,StatusCode::OK,"{body}");
    let source=body["configuration"]["assignments"].as_array().unwrap().iter().find_map(|a|a["connection_id"].as_str().filter(|id|id.starts_with("vsources:"))).unwrap().to_owned();
    app.db.lock().unwrap().execute("UPDATE engine_source_integrations SET secret='unreadable'",[]).unwrap();
    let (status,job)=request(&app,"member-token-1","POST","/api/streams",json!({"type":"movie","id":"tt0111161","only_addons":true})).await;
    assert_eq!(status,StatusCode::OK,"{job}");
    let id=job["id"].as_str().unwrap();
    let (status,poll)=request(&app,"member-token-1","GET",&format!("/api/streams/{id}?wait_ms=5000"),Value::Null).await;
    assert_eq!(status,StatusCode::OK,"{poll}");
    let event=poll["events"].as_array().unwrap().iter().find(|event|event["source"]==source).cloned().unwrap_or_else(||panic!("{poll}"));
    assert_eq!(event["error_code"],"vsources_unavailable","{poll}");
    assert_eq!(event["error"],"VIPTV Sources could not run. Check its TMDB key in Source integrations.");
    assert_eq!(poll["done"],true,"{poll}");
}
#[cfg(feature="vsources-runtime")]
#[tokio::test]
async fn reconfiguring_vsources_without_a_key_keeps_the_saved_key(){
    let (app,keys)=tmdb_fixture().await;
    let (status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",json!({"revision":0,"plugin_id":"vsources","configuration":{"providers":[]}})).await;
    assert_eq!(status,StatusCode::BAD_REQUEST,"{body}");
    assert_eq!(body["error"],"Invalid integration configuration");
    let (status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",vsources_save("accepted-key")).await;
    assert_eq!(status,StatusCode::OK,"{body}");
    let (_,schemas)=request(&app,"member-token-1","GET","/api/profiles/1/source-integrations",Value::Null).await;
    let choices:Vec<String>=schemas["schemas"][0]["provider_choices"].as_array().unwrap().iter().take(2).map(|c|c["id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(choices.len(),2,"{schemas}");
    let mut revision=schemas["revision"].as_u64().unwrap();
    for configuration in [json!({"providers":[choices[0]]}),json!({"tmdb_api_key":"  ","providers":choices})]{
        let (status,body)=request(&app,"member-token-1","PUT","/api/profiles/1/source-integrations",json!({"revision":revision,"plugin_id":"vsources","configuration":configuration})).await;
        assert_eq!(status,StatusCode::OK,"{body}");
        revision=body["configuration"]["scope"]["revision"].as_u64().unwrap();
    }
    let (_,schemas)=request(&app,"member-token-1","GET","/api/profiles/1/source-integrations",Value::Null).await;
    assert_eq!(schemas["schemas"][0]["saved_providers"],json!(choices),"{schemas}");
    assert_eq!(*keys.lock().unwrap(),vec!["accepted-key".to_string()]);
    let (id,envelope):(i64,String)=app.db.lock().unwrap().query_row("SELECT id,secret FROM engine_source_integrations",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    let secret=app.secret_vault.as_ref().unwrap().open(1,"vsources",&format!("1:{id}"),&envelope).unwrap();
    let saved:viptv_engine::source_integration::VsourcesConfiguration=serde_json::from_slice(secret.expose()).unwrap();
    assert_eq!(saved.tmdb_api_key,"accepted-key");
    assert_eq!(saved.providers,choices);
}
