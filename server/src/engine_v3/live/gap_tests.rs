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
          ('iptv:10:17',10,'17','ACC Network','USA | Sports','accnetwork.us'),
          ('iptv:10:27',10,'27','ACC Network HD','USA | Sports','accdn.us.alt'),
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

#[tokio::test]
async fn gap_specific_variant_survives_reordering_and_a_changed_listing() {
    let app = lineup();
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
         VALUES('iptv:10:9',10,'9','US | ESPN SD','Sports','espn.us');
         INSERT INTO public_guide_match_v2(live_id,source,feed,guide_id,shift_seconds)
          VALUES('iptv:10:9','provider:10','synthetic','Sports.us',3600);",
        )
        .unwrap();
    let before = review(&app).await;
    let choice = &gap(&before, 218)["choices"][1];
    assert_eq!(choice["source"], "Provider A");
    assert_eq!(choice["listing_now"], false);
    let now = util::now();
    app.db
        .lock()
        .unwrap()
        .execute_batch(&format!(
            "UPDATE provider_live SET ordinal=99-ordinal;
         INSERT INTO public_guide_programme_v1(feed,guide_id,start,stop,title)
          VALUES('synthetic','Sports.us',{now}-3610,{now}-3000,'Game');"
        ))
        .unwrap();
    let current = review(&app).await;
    assert_eq!(gap(&current, 218)["choices"][1]["listing_now"], true);
    let selected = json!({"number":218, "id":choice["id"]});
    let (status, added) = post(&app, "/apply", apply_body(&before, vec![selected])).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let page = channels(&app).await;
    let id = page[2]["id"].as_str().unwrap();
    let (status, sources) = request(
        &app,
        OWNER,
        "POST",
        &format!("/api/profiles/1/live/{id}/sources"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sources}");
    assert_eq!(sources["streams"].as_array().unwrap().len(), 1);
    assert_eq!(sources["streams"][0]["source_id"], "iptv:10");
    assert_eq!(sources["streams"][0]["quality"], "SD");
}

#[tokio::test]
async fn gap_racing_submissions_commit_only_one_batch() {
    let app = lineup();
    another_station(&app);
    let body = review(&app).await;
    let batch = apply_body(&body, vec![selection(&body, 120), selection(&body, 218)]);
    let (one, two) = tokio::join!(
        post(&app, "/apply", batch.clone()),
        post(&app, "/apply", batch)
    );
    let mut statuses = [one.0, two.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let page = channels(&app).await;
    assert_eq!(page.as_array().unwrap().len(), 4);
    assert_eq!(page[1]["number"], 120);
    assert_eq!(page[3]["number"], 218);
}

#[tokio::test]
async fn gap_new_occupant_prevents_an_entire_batch() {
    let app = lineup();
    another_station(&app);
    let body = review(&app).await;
    let batch = apply_body(&body, vec![selection(&body, 120), selection(&body, 218)]);
    app.db.lock().unwrap().execute_batch(
        "INSERT INTO live_lineup_channels(account_id,lineup_id,channel_name,category_name,channel_number)
         VALUES(1,'US_Combined','Reserved','Manual',218)"
    ).unwrap();
    assert_eq!(post(&app, "/apply", batch).await.0, StatusCode::CONFLICT);
    assert_eq!(gap(&review(&app).await, 120)["name"], "Fox News");
}

#[tokio::test]
async fn gap_review_withholds_disjoint_shifted_regional_and_numbered_text_ids() {
    let app = lineup();
    let ids = [
        "totallyunrelated.us",
        "golfpass.w.us",
        "golfpass2.us",
        "GolfPass.us@West",
        "golfpass.ca",
        "GolfPass+1.us",
        "GolfPass.TV.East.us",
        "GolfPass.us",
        "987654",
    ];
    for (index, id) in ids.iter().enumerate() {
        let stream = 30 + index;
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
             VALUES('iptv:10:'||?1,10,?1,?2,'USA | Sports',?3)",
                rusqlite::params![stream, format!("USA GolfPass{} HD", "!".repeat(index)), id],
            )
            .unwrap();
    }
    let review = review(&app).await;
    let group = gap(&review, 233);
    let choices = group["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 2, "{group}");
    assert!(choices
        .iter()
        .all(|c| c["stream"].as_str().unwrap().contains("!!!!!!!")));
    assert_eq!(group["conflict"], true);
}

#[tokio::test]
async fn gap_review_bounds_choices_and_withholds_indistinguishable_sources() {
    let app = lineup();
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "UPDATE providers SET name='https://private.example/path?token=never' WHERE id=10;
         INSERT INTO provider_live(id,provider_id,stream_id,name,category) VALUES
           ('iptv:10:500',10,'500','US| HGTV','US'),
           ('iptv:10:501',10,'501','US| HGTV','US'),
           ('iptv:10:502',10,'502','US| TNT','US');",
        )
        .unwrap();
    for i in 0..12 {
        let stream = 1000 + i;
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO provider_live(id,provider_id,stream_id,name,category)
             VALUES('iptv:20:'||?1,20,?1,?2,'USA | Sports')",
                rusqlite::params![stream, format!("US | SportsGrid{} HD", "!".repeat(i))],
            )
            .unwrap();
    }
    let review = review(&app).await;
    assert_eq!(gap(&review, 261)["choices"].as_array().unwrap().len(), 8);
    assert_eq!(gap(&review, 710)["choices"], json!([]));
    assert_eq!(gap(&review, 710)["conflict"], true);
    assert_eq!(gap(&review, 656)["choices"][0]["source"], "Live TV");
    assert!(!review.to_string().contains("private"));
    assert!(!review.to_string().contains("never"));
}

#[tokio::test]
async fn gap_review_expires_on_a_provider_generation_change_even_with_identical_rows() {
    let app = lineup();
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO provider_live_generations(provider_id,generation) VALUES(20,2);",
        )
        .unwrap();
    let body = review(&app).await;
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE provider_live_generations SET generation=3 WHERE provider_id=20",
            [],
        )
        .unwrap();
    let selected = apply_body(&body, vec![selection(&body, 218)]);
    assert_eq!(post(&app, "/apply", selected).await.0, StatusCode::CONFLICT);
    let fresh = review(&app).await;
    assert_ne!(body["revision"], fresh["revision"]);
    assert_eq!(
        gap(&body, 218)["choices"][0]["id"],
        gap(&fresh, 218)["choices"][0]["id"]
    );
}

#[cfg(feature = "live-runtime")]
#[tokio::test]
async fn gap_private_playlists_require_an_assigned_current_unambiguous_stream() {
    use std::time::{Duration, Instant};
    let app = lineup();
    let (status, _) = request(&app, OWNER, "PUT", "/api/profiles/1/source-integrations",
        json!({"revision":0,"plugin_id":"m3u","configuration":{"playlist_url":"https://fixture.example/list.m3u"}})
    ).await;
    assert_eq!(status, StatusCode::OK);
    let source = "m3u:1";
    let entries = viptv_engine::live::parse_m3u(
        "#EXTM3U\n#EXTINF:-1 group-title=\"USA | News\" tvg-id=\"foxnews.us\",Fox News\nhttps://media.example/news\n\
         #EXTINF:-1 group-title=\"USA | Movies;Hidden\",HBO\nhttps://media.example/a\n\
         #EXTINF:-1 group-title=\"USA | Movies\",TCM\nhttps://media.example/b\n\
         #EXTINF:-1 group-title=\"USA | Movies\",TCM\nhttps://media.example/c\n\
         #EXTINF:-1 group-title=\"USA | News;CA | Events\",CNBC\nhttps://media.example/foreign\n\
         #EXTINF:-1 group-title=\"USA | News;For Adults\",MSNBC\nhttps://media.example/adult\n\
         #EXTINF:-1 group-title=\"USA | News;USA | Sports West\",Newsmax\nhttps://media.example/west\n\
         #EXTINF:-1 group-title=\"USA | News;Penthouse\",Bloomberg TV\nhttps://media.example/explicit\n\
         #EXTINF:-1 group-title=\"USA | News;Delay +1h\",ABC News Live\nhttps://media.example/shifted\n",
        &url::Url::parse("https://fixture.example/list.m3u").unwrap(),source
    ).unwrap();
    let hidden = entries[1].channel.group_ids[1].clone();
    let now = util::now();
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO live_category_rules(account_id,source_id,category_id,hidden)
             VALUES(1,?1,?2,1)",
            rusqlite::params![source, hidden],
        )
        .unwrap();
        db.execute(
            "INSERT INTO live_source_schedule_v1(source,epg_id,start,stop,title)
             VALUES(?1,'foxnews.us',?2-10,?2+200,'News')",
            rusqlite::params![source, now],
        )
        .unwrap();
    }
    app.live_cache.lock().await.insert(
        source.to_owned(),
        crate::engine_v3::live::Cache {
            revision: 1,
            expires: Instant::now() + Duration::from_secs(300),
            channels: entries,
            groups: Vec::new(),
            guides: Default::default(),
            xmltv: None,
        },
    );
    let body = review(&app).await;
    let choice = &gap(&body, 120)["choices"][0];
    assert_eq!(choice["source"], "M3U live TV");
    assert_eq!(choice["listing_now"], true);
    assert_eq!(gap(&body, 418)["choices"], json!([]));
    assert_eq!(gap(&body, 484)["choices"], json!([]));
    for number in [113, 127, 130, 108, 102] {
        assert_eq!(gap(&body, number)["choices"], json!([]));
    }
    assert!(!body.to_string().contains("media.example"));
    {
        let mut cache = app.live_cache.lock().await;
        let entries = &mut cache.get_mut(source).unwrap().channels;
        let mut alternative = entries[0].clone();
        alternative.channel.id.push_str("-alternate");
        entries.push(alternative);
    }
    let selected = apply_body(&body, vec![selection(&body, 120)]);
    assert_eq!(post(&app, "/apply", selected).await.0, StatusCode::CONFLICT);
    app.live_cache
        .lock()
        .await
        .get_mut(source)
        .unwrap()
        .channels
        .pop();
    app.live_cache
        .lock()
        .await
        .get_mut(source)
        .unwrap()
        .channels[0]
        .sources[0]
        .url = "https://media.example/replaced".into();
    assert_eq!(
        post(
            &app,
            "/apply",
            apply_body(&body, vec![selection(&body, 120)])
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    app.live_cache
        .lock()
        .await
        .get_mut(source)
        .unwrap()
        .revision = 2;
    assert_eq!(gap(&review(&app).await, 120)["choices"], json!([]));
}

#[tokio::test]
async fn gap_fifty_distinct_choices_save_and_undo_together() {
    let app = lineup();
    let before = channels(&app).await;
    let first = review(&app).await;
    {
        let db = app.db.lock().unwrap();
        for group in first["gaps"].as_array().unwrap().iter().take(70) {
            let number = group["number"].as_u64().unwrap();
            db.execute(
                "INSERT INTO provider_live(id,provider_id,stream_id,name,category)
                 VALUES('iptv:20:'||?1,20,?1,?2,'USA | Channels')",
                rusqlite::params![number, group["name"].as_str().unwrap()],
            )
            .unwrap();
        }
    }
    let body = review(&app).await;
    let mut choices: Vec<_> = body["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|group| group["choices"][0]["id"].is_string())
        .take(51)
        .map(|group| json!({"number":group["number"],"id":group["choices"][0]["id"]}))
        .collect();
    assert_eq!(choices.len(), 51);
    assert_eq!(
        post(&app, "/apply", apply_body(&body, choices.clone()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    choices.pop();
    let (status, added) = post(&app, "/apply", apply_body(&body, choices)).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["added"], 50);
    let (status, undo) = post(&app, "/undo", undo_body(&added)).await;
    assert_eq!(status, StatusCode::OK, "{undo}");
    assert_eq!(undo["removed"], 50);
    assert_eq!(channels(&app).await, before);
}

#[tokio::test]
async fn gap_custom_channels_reserve_names_numbers_and_raw_streams_but_not_preset_order() {
    let app = lineup();
    another_station(&app);
    let before = review(&app).await;
    app.db.lock().unwrap().execute_batch(
        "INSERT INTO live_custom_categories(id, account_id,name) VALUES(5,1,'Custom');
         INSERT INTO live_lineup_channels(id,account_id,lineup_id,channel_name,category_name,channel_number,sort_order)
          VALUES(50,1,'custom:5','HBO','Custom',121,99),
                (51,1,'custom:5','Reserved','Custom',245,100);
         INSERT INTO live_lineup_channel_streams VALUES
          (50,'iptv:20','iptv:20:2','US| ESPN 4K','manual',100,5,1),
          (51,'iptv:20','iptv:20:3','Local Weather','manual',100,0,1);"
    ).unwrap();
    let old = apply_body(&before, vec![selection(&before, 218)]);
    assert_eq!(post(&app, "/apply", old).await.0, StatusCode::CONFLICT);
    let fresh = review(&app).await;
    assert!(fresh["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .all(|g| g["number"] != 418 && g["number"] != 245));
    assert_eq!(gap(&fresh, 218)["choices"], json!([]));
    let initial = channels(&app).await;
    let added = add(&app, &[120]).await;
    let page = channels(&app).await;
    assert_eq!(page[1]["number"], 120);
    assert_eq!(page[2]["number"], 123);
    assert_eq!(
        post(&app, "/undo", undo_body(&added)).await.0,
        StatusCode::OK
    );
    assert_eq!(channels(&app).await, initial);
}

#[tokio::test]
async fn gap_replacement_configuration_invalidates_an_unchanged_catalog() {
    let app = lineup();
    let before = review(&app).await;
    let body = apply_body(&before, vec![selection(&before, 218)]);
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE provider_credentials_v2 SET secret=secret||'changed' WHERE provider_id=20",
            [],
        )
        .unwrap();
    assert_eq!(post(&app, "/apply", body).await.0, StatusCode::CONFLICT);
    assert_ne!(before["revision"], review(&app).await["revision"]);
}

#[tokio::test]
async fn gap_review_hides_freeform_credential_markers_from_labels() {
    let app = lineup();
    for unsafe_name in [
        "API Key: demo-marker",
        "Login: viewer Pass : demo-marker",
        "Test U: demo-marker P: demo-marker",
        "aPi_kEy : demo-marker",
        "API Key demo-marker",
        "P a s s : demo-marker",
    ] {
        app.db
            .lock()
            .unwrap()
            .execute("UPDATE providers SET name=?1 WHERE id=20", [unsafe_name])
            .unwrap();
        let body = review(&app).await;
        assert_eq!(gap(&body, 218)["choices"][0]["source"], "Live TV");
        assert!(!body.to_string().contains("demo-marker"));
    }
}

#[tokio::test]
async fn gap_conflicting_category_labels_cannot_hide_an_ineligible_group() {
    let app = lineup();
    let original = review(&app).await;
    for (raw, saved) in [
        ("USA | Sports", "CA | Sports"),
        ("US | Sports", "Penthouse"),
        ("USA | Replays", "Sports"),
    ] {
        {
            let db = app.db.lock().unwrap();
            db.execute(
                "UPDATE provider_live SET category=?1 WHERE id='iptv:20:2'",
                [raw],
            )
            .unwrap();
            db.execute("UPDATE provider_live_categories_v2 SET name=?1 WHERE provider_id=20 AND id='sports'", [saved]).unwrap();
        }
        assert_eq!(
            gap(&review(&app).await, 218)["choices"],
            json!([]),
            "{raw} / {saved}"
        );
    }
    let selected = apply_body(&original, vec![selection(&original, 218)]);
    assert_eq!(post(&app, "/apply", selected).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn gap_identical_display_labels_across_providers_are_ambiguous() {
    let app = lineup();
    another_station(&app);
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "UPDATE providers SET name='Same   Source' WHERE id=10;
         UPDATE providers SET name='same source' WHERE id=20;
         INSERT INTO provider_live(id,provider_id,stream_id,name,category)
         VALUES('iptv:10:50',10,'50','us:  fox NEWS HD','News');",
        )
        .unwrap();
    let body = review(&app).await;
    let station = gap(&body, 120);
    assert_eq!(station["choices"], json!([]));
    assert_eq!(station["conflict"], true);
}

#[tokio::test]
async fn gap_review_withholds_delayed_replay_and_alternate_groups() {
    let app = lineup();
    for group in [
        "News +1h",
        "News +1hr",
        "News + 3 hours",
        "Sports -3h",
        "News −3",
        "Sports minus 3 hours",
        "Family minus three",
        "News (Time Shift)",
        "Time-Shift",
        "Live Delay",
        "Delay",
        "Timeshifted",
        "Time Shifts",
        "Catch-Up",
        "Replays",
        "Sports Regionals",
        "Sports Alternates",
        "Special Events",
        "News (E)",
        "Sports West",
        "Samsung TV+",
        "Sports+",
        "Cinema+ 4K",
    ] {
        app.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE provider_live SET category='USA | '||?1 WHERE id='iptv:20:2'",
                [group],
            )
            .unwrap();
        let body = review(&app).await;
        let choices = gap(&body, 218)["choices"].as_array().unwrap();
        let allowed = matches!(group, "Samsung TV+" | "Sports+" | "Cinema+ 4K");
        assert_eq!(choices.len(), usize::from(allowed), "{group}");
    }
}

#[tokio::test]
async fn gap_review_checks_the_whole_market_suffix_group_and_starred_marker() {
    let app = lineup();
    let aliases = [
        ("US:* GolfPass HD", "USA | Sports", Some("GolfPass.us@HD")),
        ("US: GolfPass UHD", "USA | Sports", Some("GolfPass.us2")),
        ("US: GolfPass SD", "USA | Sports", Some("GolfPass.us")),
        (
            "US: GolfPass FHD",
            "US | West Virginia",
            Some("GolfPass.us"),
        ),
        ("US: GolfPass 4K", "US | East Lansing", Some("GolfPass.us")),
        ("US:* GolfPass", "USA | Sports", None),
        ("US:* GolfPass 4K", "USA | Sports", Some("123456")),
        (
            "US:* GolfPass FHD",
            "USA | Sports",
            Some("GolfPass.us-west"),
        ),
    ];
    {
        let db = app.db.lock().unwrap();
        let insert = |id, title: &str, category: &str, guide: Option<&str>| {
            db.execute(
                "INSERT INTO provider_live(id,provider_id,stream_id,name,category,epg_channel_id)
                 VALUES('iptv:10:'||?1,10,?1,?2,?3,?4)",
                rusqlite::params![id, title, category, guide],
            )
            .unwrap();
        };
        for (i, (title, group, guide)) in aliases.into_iter().enumerate() {
            insert(100 + i, title, group, guide);
        }
        for (i, suffix) in [
            "-west", "_west", "+1", "-ca", "-ES", "-west2", " Pacific", "?lang=fr", "/hd", ":3",
            "[W]", "(w)", "-pt", "|plus", "_west@HD",
        ]
        .iter()
        .enumerate()
        {
            insert(
                200 + i,
                &format!("US | GolfPass{}", "!".repeat(i)),
                "USA | Sports",
                Some(&format!("GolfPass.us{suffix}")),
            );
        }
        for (i, group) in [
            "USA | News +1",
            "US | Sports West",
            "US | Sports West HD",
            "LATAM | US Deportes",
            "USA | East",
            "US | Canadian Events",
            "USA | Pacific",
            "US | CA | Sports",
        ]
        .iter()
        .enumerate()
        {
            insert(
                300 + i,
                &format!("US | GolfPass HD{}", "!".repeat(i)),
                group,
                None,
            );
        }
    }
    let body = review(&app).await;
    let group = gap(&body, 233);
    assert_eq!(group["conflict"], true);
    let choices = group["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 5, "{group}");
    for (label, _, _) in &aliases[..5] {
        assert!(choices.iter().any(|c| c["stream"] == *label), "{group}");
    }
}
