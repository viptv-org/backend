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
