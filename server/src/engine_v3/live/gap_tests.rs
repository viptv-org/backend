use super::*;

const LINEUPS: &str = "/api/iptv/live/lineups";
const US: &str = "US_Combined";
const OWNER: &str = "member-token-1";

fn lineup() -> crate::App {
    let app = fixture();
    seed(&app);
    crate::test_support::encrypt_fixture_sources(&app);
    app.db.lock().unwrap().execute_batch(
        "INSERT INTO live_view_settings(account_id,mode,active_lineup_id)
          VALUES(1,'lineup','US_Combined');
         INSERT INTO live_lineup_channels(id,account_id,lineup_id,channel_name,category_name,channel_number,sort_order)
          VALUES(40,1,'US_Combined','CNN','News',115,0),
                (41,1,'US_Combined','Manual','News',123,1),
                (42,1,'US_Combined','FOX Weather','News',129,2),
                (43,1,'UK_Combined','ESPN','Sports',218,0);
         INSERT INTO live_lineup_channel_streams VALUES
          (40,'iptv:10','iptv:10:1','US| CNN FHD','manual',100,3,7),
          (40,'iptv:20','iptv:20:1','US| CNN 4K','manual',100,5,4),
          (41,'iptv:10','iptv:10:2','US| ESPN FHD','manual',100,3,1);"
    ).unwrap();
    app
}

async fn post(app: &crate::App, path: &str, body: Value) -> (StatusCode, Value) {
    request(app, OWNER, "POST", &format!("{LINEUPS}/gaps{path}"), body).await
}

async fn review(app: &crate::App) -> Value {
    let (status, body) = post(app, "", json!({"lineup_id":US})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lineup_id"], US);
    assert!(opaque(&body["revision"]));
    body
}

fn opaque(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        (1..=128).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn gap(body: &Value, number: u32) -> &Value {
    body["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gap| gap["number"] == number)
        .unwrap_or_else(|| panic!("expected a gap at {number}"))
}

#[tokio::test]
async fn gap_review_uses_saved_occupancy_and_the_selected_streams_own_listings() {
    let app = lineup();
    let now = util::now();
    app.db.lock().unwrap().execute_batch(&format!(
        "INSERT INTO provider_live(id,provider_id,stream_id,name,category_id,category,epg_channel_id) VALUES
          ('iptv:10:3',10,'3','[US] ESPN HD','sport','US Sports','espn.us'),
          ('iptv:10:4',10,'4','US: ESPN UHD','sport','US Sports','ESPN.ca'),
          ('iptv:10:5',10,'5','US: ESPN FHD','hidden','US Sports','espn.us'),
          ('iptv:10:6',10,'6','US: ESPN','sport','US Sports','espn.us');
         UPDATE provider_live SET epg_channel_id='espn.us' WHERE id='iptv:20:2';
         UPDATE provider_live SET is_adult=1 WHERE id='iptv:10:6';
         INSERT INTO live_category_rules(account_id,source_id,category_id,hidden)
          VALUES(1,'iptv:10','hidden',1),(1,'lineup:US_Combined','News',1);
         INSERT INTO provider_schedule_v1(provider_id,epg_id,start,stop,title)
          VALUES(10,'espn.us',{now}-10,{now}+100,'Sports'),
                (20,'espn.us',{now}-200,{now}-1,'Earlier');"
    )).unwrap();
    let body = review(&app).await;
    let gaps = body["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 459);
    let numbers: Vec<_> = gaps.iter().map(|g| g["number"].as_u64().unwrap()).collect();
    assert!(numbers.windows(2).all(|pair| pair[0] < pair[1]));
    assert!([115, 122, 123, 129].iter().all(|n| !numbers.contains(n)));
    let espn = gap(&body, 218);
    assert_eq!(espn["name"], "ESPN");
    assert_eq!(espn["category"], "Sports");
    assert_eq!(espn["conflict"], true);
    let choices = espn["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 2, "{espn}");
    for choice in choices {
        assert!(opaque(&choice["id"]));
        assert_eq!(choice["evidence"], "name");
        match choice["source"].as_str().unwrap() {
            "Provider A" => {
                assert_eq!(choice["stream"], "[US] ESPN HD");
                assert_eq!(choice["listing_now"], true);
            }
            "Provider B" => {
                assert_eq!(choice["stream"], "US| ESPN 4K");
                assert_eq!(choice["listing_now"], false);
            }
            other => panic!("unexpected source: {other}"),
        }
    }
    assert!(!body.to_string().contains("iptv:"));
    assert!(!body.to_string().contains("://"));
}

async fn channels(app: &crate::App) -> Value {
    let (status, page) = request(
        app,
        OWNER,
        "GET",
        "/api/profiles/1/live/channels",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["channels"].clone()
}

fn selection(body: &Value, number: u32) -> Value {
    json!({"number":number, "id":gap(body, number)["choices"][0]["id"]})
}

fn apply_body(body: &Value, choices: Vec<Value>) -> Value {
    json!({"lineup_id":US, "revision":body["revision"], "choices":choices})
}

#[tokio::test]
async fn gap_apply_preserves_manual_channels_and_adds_only_the_chosen_source() {
    let app = lineup();
    let before = channels(&app).await;
    let review = review(&app).await;
    let body = apply_body(&review, vec![selection(&review, 218)]);
    let (status, applied) = post(&app, "/apply", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["added"], 1);
    assert!(opaque(&applied["undo"]));
    assert_eq!(post(&app, "/apply", body).await.0, StatusCode::CONFLICT);
    let after = channels(&app).await;
    assert_eq!(after[0], before[0]);
    assert_eq!(after[1], before[1]);
    assert_eq!(after[2]["card"]["title"], "ESPN");
    assert_eq!(after[2]["number"], 218);
    assert_eq!(after[2]["source_count"], 1);
    assert_eq!(after[2]["connection_id"], "iptv:20");
}

fn undo_body(added: &Value) -> Value {
    json!({"lineup_id":US, "undo":added["undo"]})
}

#[tokio::test]
async fn gap_undo_removes_only_the_last_addition_once() {
    let app = lineup();
    let before = channels(&app).await;
    let body = review(&app).await;
    let req = apply_body(&body, vec![selection(&body, 218)]);
    let (_, applied) = post(&app, "/apply", req.clone()).await;
    let undo = undo_body(&applied);
    let (status, result) = post(&app, "/undo", undo.clone()).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result, json!({"removed":1}));
    assert_eq!(channels(&app).await, before);
    assert_eq!(post(&app, "/undo", undo).await.0, StatusCode::CONFLICT);
    assert_eq!(post(&app, "/apply", req).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn gap_review_requires_positive_us_evidence_and_consistent_ids() {
    let app = lineup();
    app.db.lock().unwrap().execute_batch(
        "INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id) VALUES
          ('iptv:10:10',10,'10','Portlandia','EU | FRANCE PLUTO',NULL),
          ('iptv:10:11',10,'11','Portlandia','US | Movies','series.us'),
          ('iptv:10:12',10,'12','Another Series','US | Movies','series.us'),
          ('iptv:10:13',10,'13','[US] ABC Localish HD','US | News','localish.us'),
          ('iptv:10:14',10,'14','Localish','USA | News','localish.us'),
          ('iptv:10:15',10,'15','ACC Digital Network','USA | Sports','accdn.us'),
          ('iptv:10:16',10,'16','ACCDN','USA | Sports','accdn.us'),
          ('iptv:10:17',10,'17','ACC Network','USA | Sports','acc.us'),
          ('iptv:10:18',10,'18','HBO','Movies',NULL),
          ('iptv:10:19',10,'19','US | TLC','EU | FRANCE PLUTO',NULL);"
    ).unwrap();
    let body = review(&app).await;
    for number in [818, 418, 721] {
        assert_eq!(gap(&body, number)["choices"], json!([]), "{number}");
    }
    for (number, count) in [(101, 2), (201, 2), (202, 1)] {
        let gap = gap(&body, number);
        assert_eq!(gap["choices"].as_array().unwrap().len(), count, "{gap}");
    }
}

async fn add(app: &crate::App, numbers: &[u32]) -> Value {
    let body = review(app).await;
    let choices = numbers.iter().map(|&n| selection(&body, n)).collect();
    let (status, added) = post(app, "/apply", apply_body(&body, choices)).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["added"], numbers.len());
    added
}

fn another_station(app: &crate::App) {
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO provider_live(id,provider_id,stream_id,name,category,category_id)
         VALUES('iptv:20:12',20,'12','US: Fox News HD','News','news')",
            [],
        )
        .unwrap();
}

#[tokio::test]
async fn gap_undo_survives_unrelated_edits_but_never_rolls_back_a_newer_change() {
    let app = lineup();
    another_station(&app);
    let first = add(&app, &[218]).await;
    let latest = add(&app, &[120]).await;
    assert_eq!(
        post(&app, "/undo", undo_body(&first)).await.0,
        StatusCode::CONFLICT
    );
    let page = channels(&app).await;
    assert_eq!(page[1]["number"], 120);
    assert_eq!(page[2]["number"], 123);
    let (status, _) = request(
        &app,
        OWNER,
        "PUT",
        "/api/iptv/live/epg-pin",
        json!({"channel_id":"lineup:40","epg_id":"cnn.us"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(
        &app,
        OWNER,
        "PUT",
        "/api/profiles/1/live/lineup:40/favorite",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        post(&app, "/undo", undo_body(&latest)).await.0,
        StatusCode::OK
    );
    let page = channels(&app).await;
    assert_eq!(page[0]["epg_source"], "pinned");
    assert_eq!(page[0]["favorite"], true);
    assert_eq!(page[2]["number"], 218);
    assert_eq!(
        post(&app, "/undo", undo_body(&first)).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn gap_edited_batch_is_preserved_in_full() {
    for edit in [
        "UPDATE live_lineup_channel_streams SET priority=20 WHERE channel_id=(SELECT id FROM live_lineup_channels WHERE channel_number=120)",
        "UPDATE live_lineup_channels SET channel_name='Edited' WHERE channel_number=120",
        "INSERT INTO live_epg_pins SELECT account_id,'lineup:'||id,'manual.us' FROM live_lineup_channels WHERE channel_number=120",
        "INSERT INTO engine_live_favorites SELECT 1,'lineup:'||id,'lineup',0 FROM live_lineup_channels WHERE channel_number=120",
        "UPDATE providers SET enabled=0 WHERE id=20",
    ] {
        let app = lineup();
        another_station(&app);
        let batch = add(&app,&[120,218]).await;
        app.db.lock().unwrap().execute(edit,[]).unwrap();
        assert_eq!(post(&app, "/undo", undo_body(&batch)).await.0, StatusCode::CONFLICT,"{edit}");
        let remaining = review(&app).await;
        assert!(remaining["gaps"].as_array().unwrap().iter().all(|g| g["number"] != 120 && g["number"] != 218));
    }
}

#[tokio::test]
async fn gap_stale_or_forged_selection_cannot_partially_save() {
    let app = lineup();
    another_station(&app);
    let body = review(&app).await;
    let valid = selection(&body, 120);
    let selected = selection(&body, 218);
    let before = channels(&app).await;
    for choices in [
        vec![],
        vec![valid.clone(); 51],
        vec![valid.clone(), valid.clone()],
        vec![valid.clone(), json!({"number":218, "id":valid["id"]})],
        vec![json!({"number":218, "id":"unsafe://data"})],
        vec![json!({"number":218, "id":"x", "priority":99})],
    ] {
        assert_eq!(
            post(&app, "/apply", apply_body(&body, choices)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let forged = apply_body(
        &body,
        vec![valid.clone(), json!({"number":218, "id":"invented"})],
    );
    assert_eq!(post(&app, "/apply", forged).await.0, StatusCode::CONFLICT);
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE provider_live SET name='US| ESPN West' WHERE id='iptv:20:2'",
            [],
        )
        .unwrap();
    let stale = apply_body(&body, vec![valid, selected]);
    assert_eq!(post(&app, "/apply", stale).await.0, StatusCode::CONFLICT);
    assert_eq!(channels(&app).await, before);
}

#[tokio::test]
async fn gap_tokens_are_bound_to_their_profile_session_and_account() {
    let app = lineup();
    let batch = review(&app).await;
    let body = apply_body(&batch, vec![selection(&batch, 218)]);
    app.db.lock().unwrap().execute_batch(&format!(
        "INSERT INTO profiles(id,name,avatar_seed,presentation_complete)
           VALUES(3,'Other','fixture-other',1);
         INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(3,2,0);
         UPDATE auth_sessions SET profile_id=3 WHERE id='s2';
         INSERT INTO live_view_settings(account_id,mode,active_lineup_id)
           VALUES(2,'lineup','US_Combined');
         INSERT INTO auth_sessions(id,account_id,profile_id,access_hash,refresh_hash,csrf_hash,kind,
                                   device_name,access_expires,refresh_expires,created_at)
           SELECT 'other',1,1,'{}','refreshOther','unused',kind,'Other',access_expires,refresh_expires,0
           FROM auth_sessions WHERE id='s1';", crate::auth::hash("other-session")
    )).unwrap();
    let (status, other) = request(
        &app,
        "member-token-2",
        "POST",
        &format!("{LINEUPS}/gaps"),
        json!({"lineup_id":US}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["gaps"].as_array().unwrap().len(), 463);
    assert!(other["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .all(|g| g["choices"] == json!([])));
    for token in ["member-token-2", "other-session"] {
        assert_eq!(
            request(
                &app,
                token,
                "POST",
                &format!("{LINEUPS}/gaps/apply"),
                body.clone()
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
    }
    let applied = add(&app, &[218]).await;
    for token in ["member-token-2", "other-session"] {
        assert_eq!(
            request(
                &app,
                token,
                "POST",
                &format!("{LINEUPS}/gaps/undo"),
                undo_body(&applied)
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
    }
    assert_eq!(
        post(&app, "/undo", undo_body(&applied)).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn gap_review_respects_profile_assignments_and_changed_access() {
    let app = lineup();
    let original = review(&app).await;
    let body = apply_body(&original, vec![selection(&original, 218)]);
    let (status, updated) = request(&app,OWNER,"PUT","/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[{"connection_id":"iptv:10","enabled":["LiveTv"]}]})).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(gap(&review(&app).await, 218)["choices"], json!([]));
    assert_eq!(
        post(&app, "/apply", body.clone()).await.0,
        StatusCode::CONFLICT
    );
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1)",
            [],
        )
        .unwrap();
    assert_eq!(
        post(&app, "", json!({"lineup_id":US})).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(post(&app, "/apply", body).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        post(&app, "/undo", json!({"lineup_id":US,"undo":"invalid"}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn gap_review_scopes_platform_badges_and_vetted_spellings_to_us_slots() {
    let app = lineup();
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO provider_live(id,provider_id,stream_id,name,category) VALUES
          ('iptv:10:10',10,'10','[US] Game Show Network HD [sᴛᴠ+]','USA | SAMSUNG TV+'),
          ('iptv:10:11',10,'11','US| Game Show Network FHD ▪ᴘʟᴇx▪','USA | PLEX'),
          ('iptv:10:12',10,'12','US| Game Show Central [STV+]','USA | Samsung TV+'),
          ('iptv:10:13',10,'13','US| Game Show Network [STV+]','USA | PLEX'),
          ('iptv:10:14',10,'14','US| Game Show Network ▪PLEX▪','USA | TV'),
          ('iptv:10:15',10,'15','US| Game Show Network [STV+] (W)','USA | Samsung TV+'),
          ('iptv:10:16',10,'16','US| Game Show Network+ [STV+]','USA | Samsung TV+'),
          ('iptv:10:17',10,'17','US| MGM+ HD [STV+]','USA | Samsung TV+'),
          ('iptv:10:18',10,'18','US| MGM [STV+]','USA | Samsung TV+'),
          ('iptv:10:19',10,'19','|US| MLB Strike Zone HD','AM | USA SPORTS'),
          ('iptv:10:20',10,'20','USA ESPN SEC Network UHD','USA | SPORTS'),
          ('iptv:10:21',10,'21','US: TNA Wrestling HD','| US | Sports'),
          ('iptv:10:22',10,'22','US | Spectrum SportsNet LA Dodgers','USA | SPORTS'),
          ('iptv:10:23',10,'23','US | Family Feud Steve Harvey','USA | GAME SHOWS'),
          ('iptv:10:24',10,'24','US | RV TV','USA | Travel'),
          ('iptv:10:25',10,'25','US | TNA','US | 24/7 Entertainment'),
          ('iptv:10:26',10,'26','US | TNA','US | Events'),
          ('iptv:10:27',10,'27','US | TNA','US | Locals'),
          ('iptv:10:28',10,'28','US | TNA West','US | Sports'),
          ('iptv:10:29',10,'29','US | TNA +1','US | Sports'),
          ('iptv:10:30',10,'30','US | TNA 2','US | Sports');",
        )
        .unwrap();
    let body = review(&app).await;
    for (number, count, evidence) in [
        (814, 2, "platform"),
        (434, 1, "platform"),
        (238, 1, "alias"),
        (258, 1, "alias"),
        (270, 1, "alias"),
        (336, 1, "alias"),
        (813, 1, "alias"),
        (1523, 1, "alias"),
    ] {
        let group = gap(&body, number);
        let choices = group["choices"].as_array().unwrap();
        assert_eq!(choices.len(), count, "{group}");
        assert!(choices.iter().all(|c| c["evidence"] == evidence), "{group}");
    }
    assert_eq!(gap(&body, 270)["conflict"], true);
    assert_eq!(gap(&body, 335)["choices"], json!([]));
    assert_eq!(gap(&body, 237)["choices"], json!([]));
}
