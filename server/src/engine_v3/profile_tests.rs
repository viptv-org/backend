use crate::{auth_integration_tests::fixture, test_support::request, *};
#[tokio::test]
async fn typed_profile_crud_preserves_ownership_avatar_and_primary_protection() {
    let app = fixture();
    let (status, list) =
        request(&app, "member-token-1", "GET", "/api/profiles", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["capabilities"]["profile_pin"]["availability"],
        "Available"
    );
    assert_eq!(list["profiles"][0]["locked"], false);
    let (status, profile) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Typed profile","avatar_id":"zayne"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{profile}");
    let id = profile["id"].as_str().unwrap();
    assert_eq!(profile["avatar_id"], "zayne");
    assert_eq!(profile["avatar_style"], "critters");
    assert_eq!(profile["avatar_choice"], Value::Null);
    assert!(profile["avatar_url"].as_str().is_some_and(|url| !url.is_empty()));
    assert_eq!(profile["can_delete"], true);
    let path = format!("/api/profiles/{id}");
    let (status, renamed) = request(
        &app,
        "member-token-1",
        "PATCH",
        &path,
        json!({"name":"Renamed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["avatar_id"], "zayne");
    for method in ["PATCH", "DELETE"] {
        assert_eq!(
            request(
                &app,
                "member-token-2",
                method,
                &path,
                json!({"name":"Intruder"})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            &format!("{path}/pin"),
            json!({"pin":"1234"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, pin) = request(
        &app,
        "member-token-1",
        "GET",
        &format!("{path}/pin"),
        json!({}),
    )
    .await;
    assert_eq!(pin["availability"], "Available");
    assert_eq!(pin["configured"], true);
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "DELETE",
            "/api/profiles/1",
            json!({})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&app, "member-token-1", "DELETE", &path, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM engine_profile_presentation WHERE profile_id=?1",
                [id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn restricted_profile_management_uses_existing_account_parent_grant() {
    let app = fixture();
    let (_, other) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Other profile"}),
    )
    .await;
    let other_id = other["id"].as_str().unwrap();
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/parent/pin",
            json!({"pin":"2468"})
        )
        .await
        .0,
        StatusCode::OK
    );
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age,revision) VALUES(1,1,12,1)",
            [],
        )
        .unwrap();
    let (status, list) =
        request(&app, "member-token-1", "GET", "/api/profiles", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["capabilities"]["create"]["availability"],
        "NeedsAuthorization"
    );
    let target = list["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == other_id)
        .unwrap();
    assert_eq!(target["locked"], true);
    assert_eq!(target["lock_kind"], "parent");
    assert_eq!(target["selection_requires_parent"], true);
    let (status, bootstrap) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/bootstrap",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bootstrap}");
    assert_eq!(bootstrap["profile_management"], list);
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/profiles",
            json!({"name":"Blocked"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, unlock) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/parent/unlock",
        json!({"pin":"2468"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unlock}");
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/profiles",
            json!({"name":"Allowed","avatar_id":"initial-blue"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "POST",
            "/api/profiles",
            json!({"name":"Unknown avatar","avatar_id":"invalid"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}
#[tokio::test]
async fn profile_preferences_are_private_independently_versioned_and_reject_stale_edits() {
    let app = fixture();
    let (status, defaults) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(defaults["revision"], 0);
    let mut prefs = defaults["preferences"].clone();
    prefs["preferred_audio_language"] = json!("en-US");
    prefs["max_quality_height"] = json!(1080);
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision":0,"preferences":prefs}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["revision"], 1);
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/preferences",
            json!({"revision":0,"preferences":prefs})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &app,
            "member-token-2",
            "GET",
            "/api/profiles/1/preferences",
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn profile_management_exposes_scalar_kids_and_the_actual_age_ceiling() {
    let app = fixture();
    let (status, normal) =
        request(&app, "member-token-1", "GET", "/api/profiles", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(normal["profiles"][0]["kids"], false);
    assert_eq!(normal["profiles"][0]["max_age"], 12);
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age,revision)VALUES(1,1,7,1)",
            [],
        )
        .unwrap();
    let (status, kids) =
        request(&app, "member-token-1", "GET", "/api/profiles", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{kids}");
    assert_eq!(kids["profiles"][0]["kids"], true);
    assert_eq!(kids["profiles"][0]["max_age"], 7);
    assert!(kids["profiles"][0]["kids"].is_boolean());
}

#[tokio::test]
async fn display_preferences_project_controls_persist_and_validate() {
    let app = fixture();
    let (status, defaults) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let display = &defaults["display"];
    assert_eq!(display["accent_color"], "#F5C542");
    assert_eq!(display["show_ratings"], true);
    assert_eq!(display["text_size"], "default");
    assert_eq!(display["reduce_motion"], "follow");
    assert_eq!(display["screen_saver_minutes"], 5);
    assert_eq!(display["screen_inset"], 0);
    let controls = defaults["controls"].as_array().unwrap();
    let display_controls: Vec<_> = controls
        .iter()
        .filter(|control| control["group"] == "display")
        .collect();
    assert_eq!(display_controls.len(), 6);
    let accent = display_controls
        .iter()
        .find(|control| control["id"] == "accent_color")
        .unwrap();
    assert_eq!(accent["label"], "Accent colour");
    assert_eq!(accent["description"], "Progress bars, marks and toggles");
    assert_eq!(accent["kind"], "swatches");
    assert_eq!(accent["choices"][0]["value"], "#F5C542");
    let inset = display_controls
        .iter()
        .find(|control| control["id"] == "screen_inset")
        .unwrap();
    assert_eq!(inset["label"], "Fit to screen");
    assert_eq!(inset["kind"], "calibration");
    assert_eq!(inset["max"], 20);

    let mut display = display.clone();
    display["accent_color"] = json!("#62D9BC");
    display["screen_saver_minutes"] = json!(10);
    display["screen_inset"] = json!(4);
    display["reduce_motion"] = json!("on");
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision":0,"display":display}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["display"]["accent_color"], "#62D9BC");
    assert_eq!(saved["preferences"]["subtitle_mode"], "always");

    let (status, reread) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reread["revision"], 1);
    assert_eq!(reread["display"]["screen_saver_minutes"], 10);
    assert_eq!(reread["display"]["screen_inset"], 4);

    let (_, revisions) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/revisions",
        Value::Null,
    )
    .await;
    assert_eq!(revisions["preferences"], "1");

    let mut prefs = reread["preferences"].clone();
    prefs["subtitle_mode"] = json!("never");
    prefs["subtitles_enabled"] = json!(false);
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision":1,"preferences":prefs}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["display"]["accent_color"], "#62D9BC");

    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/preferences",
            json!({"revision":0,"display":display})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn display_preferences_reject_invalid_values_and_empty_updates() {
    let app = fixture();
    let (_, defaults) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    let display = defaults["display"].clone();
    for change in [
        json!({"accent_color":"#123456"}),
        json!({"screen_saver_minutes":7}),
        json!({"screen_inset":21}),
    ] {
        let mut invalid = display.clone();
        for (key, value) in change.as_object().unwrap() {
            invalid[key] = value.clone();
        }
        assert_eq!(
            request(
                &app,
                "member-token-1",
                "PUT",
                "/api/profiles/1/preferences",
                json!({"revision":0,"display":invalid})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut unknown = display.clone();
    unknown["theme"] = json!("dark");
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/preferences",
            json!({"revision":0,"display":unknown})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        request(
            &app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/preferences",
            json!({"revision":0})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut lower = display.clone();
    lower["accent_color"] = json!("#ff8b5c");
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/preferences",
        json!({"revision":0,"display":lower}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["display"]["accent_color"], "#FF8B5C");
}

#[tokio::test]
async fn playback_controls_match_the_board_order_and_toggle_copy() {
    let app = fixture();
    let (status, snapshot) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/preferences",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let controls = snapshot["controls"].as_array().unwrap();
    let playback: Vec<_> = controls
        .iter()
        .filter(|control| control["group"] == "playback")
        .map(|control| control["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        playback,
        [
            "next_episode_button",
            "skip_intros",
            "skip_credits",
            "remembered_source_reuse",
            "source_selection",
            "max_quality_height",
            "hdr_preference",
            "match_frame_rate"
        ]
    );
    let next = controls
        .iter()
        .find(|control| control["id"] == "next_episode_button")
        .unwrap();
    assert_eq!(next["label"], "Next episode button");
    assert_eq!(
        next["description"],
        "Shows during the credits"
    );
    assert_eq!(next["choices"][0]["value"], true);
    let start_subtitles = controls
        .iter()
        .find(|control| control["id"] == "subtitle_mode")
        .unwrap();
    assert_eq!(start_subtitles["group"], "subtitles");
    assert_eq!(start_subtitles["label"], "Subtitles");
    assert_eq!(
        start_subtitles["choices"],
        json!([
            {"label":"Always","value":"always"},
            {"label":"When audio isn’t English","value":"foreign","description":"Signs & songs on dubs"},
            {"label":"Never","value":"never"}
        ])
    );
    let subtitles: Vec<_> = controls
        .iter()
        .filter(|control| control["group"] == "subtitles")
        .map(|control| control["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        subtitles,
        [
            "preferred_audio_language",
            "subtitle_mode",
            "preferred_subtitle_language",
            "subtitle_font_scale",
            "subtitle_background_color",
            "subtitle_text_color",
            "subtitle_edge_style",
            "subtitle_lift"
        ]
    );
    let prefs = &snapshot["preferences"];
    assert_eq!(prefs["next_episode_button"], true);
    assert_eq!(prefs["skip_intros"], true);
    assert_eq!(prefs["skip_credits"], true);
    let credits = controls
        .iter()
        .find(|control| control["id"] == "skip_credits")
        .unwrap();
    assert_eq!(credits["label"], "Skip credits and outros automatically");
    assert_eq!(credits["choices"][0]["value"], true);
    assert_eq!(prefs["match_frame_rate"], true);
}

#[tokio::test]
async fn phone_subtitle_values_select_on_tv_and_older_clients_still_get_a_full_page() {
    let app = fixture();
    let path = "/api/profiles/1/preferences";
    let (status, initial) = request(&app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    let controls = &initial["controls"];
    let selected_label = |controls: &Value, id: &str, value: &Value| -> Option<String> {
        controls
            .as_array()?
            .iter()
            .find(|control| control["id"] == id)?
            ["choices"]
            .as_array()?
            .iter()
            .find(|choice| choice["value"] == *value)?["label"]
            .as_str()
            .map(str::to_owned)
    };
    assert!(selected_label(controls, "subtitle_edge_style", &json!("outline")).is_some());
    assert_eq!(selected_label(controls, "subtitle_edge_style", &json!("glow")), None);
    let choices = |id: &str| -> Vec<(String, Value)> {
        controls
            .as_array()
            .unwrap()
            .iter()
            .find(|control| control["id"] == id)
            .unwrap()["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| (choice["label"].as_str().unwrap().to_owned(), choice["value"].clone()))
            .collect()
    };
    assert_eq!(
        choices("subtitle_background_color"),
        vec![
            ("None".into(), json!("#00000000")),
            ("25%".into(), json!("#40000000")),
            ("50%".into(), json!("#80000000")),
            ("75%".into(), json!("#BF000000")),
            ("100%".into(), json!("#FF000000")),
        ]
    );
    assert_eq!(
        choices("subtitle_edge_style"),
        vec![
            ("Outline".into(), json!("outline")),
            ("Shadow".into(), json!("shadow")),
            ("None".into(), json!("none")),
        ]
    );
    assert_eq!(
        choices("subtitle_lift"),
        vec![
            ("Bottom".into(), json!(0)),
            ("Raised".into(), json!(10)),
            ("High".into(), json!(20)),
        ]
    );
    assert_eq!(
        choices("subtitle_font_scale"),
        vec![
            ("Small".into(), json!(0.75)),
            ("Medium".into(), json!(1.0)),
            ("Large".into(), json!(1.25)),
            ("Extra large".into(), json!(1.5)),
        ]
    );
    assert_eq!(
        choices("subtitle_text_color"),
        vec![
            ("White".into(), json!("#FFFFFF")),
            ("Yellow".into(), json!("#FFE16B")),
            ("Blue".into(), json!("#7AE0EC")),
            ("Green".into(), json!("#B5EF98")),
        ]
    );

    let mut revision = initial["revision"].as_u64().unwrap();
    let mut prefs = initial["preferences"].clone();
    for (value, expected) in [
        (json!("#00000000"), "None"),
        (json!("#40000000"), "25%"),
        (json!("#80000000"), "50%"),
        (json!("#BF000000"), "75%"),
        (json!("#FF000000"), "100%"),
    ] {
        prefs["subtitle_background_color"] = value;
        let (status, saved) = request(
            &app,
            "member-token-1",
            "PUT",
            path,
            json!({"revision": revision, "preferences": prefs}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(
            selected_label(&saved["controls"], "subtitle_background_color", &saved["preferences"]["subtitle_background_color"]).as_deref(),
            Some(expected)
        );
        revision = saved["revision"].as_u64().unwrap();
        prefs = saved["preferences"].clone();
    }
    for (value, expected) in [(json!(0), "Bottom"), (json!(10), "Raised"), (json!(20), "High")] {
        prefs["subtitle_lift"] = value;
        let (status, saved) = request(
            &app,
            "member-token-1",
            "PUT",
            path,
            json!({"revision": revision, "preferences": prefs}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(
            selected_label(&saved["controls"], "subtitle_lift", &saved["preferences"]["subtitle_lift"]).as_deref(),
            Some(expected)
        );
        revision = saved["revision"].as_u64().unwrap();
        prefs = saved["preferences"].clone();
    }
    for (value, expected) in [(json!("outline"), "Outline"), (json!("shadow"), "Shadow"), (json!("none"), "None")] {
        prefs["subtitle_edge_style"] = value;
        let (status, saved) = request(
            &app,
            "member-token-1",
            "PUT",
            path,
            json!({"revision": revision, "preferences": prefs}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(
            selected_label(&saved["controls"], "subtitle_edge_style", &saved["preferences"]["subtitle_edge_style"]).as_deref(),
            Some(expected)
        );
        revision = saved["revision"].as_u64().unwrap();
        prefs = saved["preferences"].clone();
    }

    prefs["subtitle_edge_style"] = json!("shadow");
    prefs["subtitle_lift"] = json!(20);
    prefs["subtitle_background_color"] = json!("#BF000000");
    prefs["subtitle_text_color"] = json!("#FFE16B");
    prefs["subtitle_font_scale"] = json!(1.25);
    let (status, saved) = request(
        &app,
        "member-token-1",
        "PUT",
        path,
        json!({"revision": revision, "preferences": prefs}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut older = saved["preferences"].clone();
    older.as_object_mut().unwrap().remove("subtitle_edge_style");
    older.as_object_mut().unwrap().remove("subtitle_lift");
    older["subtitle_font_scale"] = json!(1.25);
    let (status, kept) = request(
        &app,
        "member-token-1",
        "PUT",
        path,
        json!({"revision": saved["revision"], "preferences": older}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["preferences"]["subtitle_edge_style"], "shadow");
    assert_eq!(kept["preferences"]["subtitle_lift"], 20);
    let page = &kept["controls"];
    let known = [
        "preferred_audio_language",
        "subtitle_mode",
        "preferred_subtitle_language",
        "subtitle_font_scale",
        "subtitle_background_color",
        "subtitle_text_color",
    ];
    let mut ids = std::collections::HashSet::new();
    for control in page.as_array().unwrap() {
        assert!(ids.insert(control["id"].as_str().unwrap().to_owned()));
        assert!(!control["label"].as_str().unwrap().is_empty());
        if control["kind"] == "calibration" {
            assert!(control["min"].is_number() && control["max"].is_number());
            continue;
        }
        let choices = control["choices"].as_array().unwrap();
        assert!(!choices.is_empty());
        for choice in choices {
            assert!(!choice["label"].as_str().unwrap().is_empty());
            assert!(choice.get("value").is_some());
        }
    }
    for id in known {
        assert!(page.as_array().unwrap().iter().any(|control| control["id"] == id), "older TV page lost {id}");
    }
    assert_eq!(
        selected_label(page, "subtitle_font_scale", &kept["preferences"]["subtitle_font_scale"]).as_deref(),
        Some("Large")
    );
    assert_eq!(
        selected_label(page, "subtitle_background_color", &kept["preferences"]["subtitle_background_color"]).as_deref(),
        Some("75%")
    );
    assert_eq!(
        selected_label(page, "subtitle_text_color", &kept["preferences"]["subtitle_text_color"]).as_deref(),
        Some("Yellow")
    );
    assert_eq!(
        selected_label(page, "subtitle_edge_style", &kept["preferences"]["subtitle_edge_style"]).as_deref(),
        Some("Shadow")
    );
    assert_eq!(
        selected_label(page, "subtitle_lift", &kept["preferences"]["subtitle_lift"]).as_deref(),
        Some("High")
    );
}

fn selected_choice_label(controls: &Value, id: &str, value: &Value) -> Option<String> {
    controls
        .as_array()?
        .iter()
        .find(|control| control["id"] == id)?
        ["choices"]
        .as_array()?
        .iter()
        .find(|choice| choice["value"] == *value)?["label"]
        .as_str()
        .map(str::to_owned)
}

#[tokio::test]
async fn legacy_tv_subtitle_values_read_as_the_new_ones_without_rewriting_storage() {
    let app = fixture();
    let path = "/api/profiles/1/preferences";
    let stored = || -> Value {
        let db = app.db.lock().unwrap();
        let raw: String = db
            .query_row(
                "SELECT value FROM engine_profile_preferences WHERE profile_id=1 AND account_id=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };
    let (status, defaults) = request(&app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{defaults}");
    let save = |revision: u64, preferences: Value| {
        let app = &app;
        async move {
            let (status, body) = request(
                app,
                "member-token-1",
                "PUT",
                path,
                json!({"revision": revision, "preferences": preferences}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }
    };

    let mut legacy = defaults["preferences"].clone();
    legacy["subtitle_background_color"] = json!("#000000CC");
    legacy["subtitle_text_color"] = json!("#F5C542");
    legacy["subtitle_font_scale"] = json!(0.8);
    let saved = save(0, legacy).await;
    assert_eq!(stored()["subtitle_background_color"], "#000000CC");
    assert_eq!(stored()["subtitle_text_color"], "#F5C542");
    assert_eq!(stored()["subtitle_font_scale"], 0.8);

    let (status, read) = request(&app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["revision"], saved["revision"]);
    assert_eq!(read["preferences"]["subtitle_background_color"], "#BF000000");
    assert_eq!(read["preferences"]["subtitle_text_color"], "#FFE16B");
    assert_eq!(read["preferences"]["subtitle_font_scale"], 0.75);
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_background_color", &read["preferences"]["subtitle_background_color"]).as_deref(),
        Some("75%")
    );
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_text_color", &read["preferences"]["subtitle_text_color"]).as_deref(),
        Some("Yellow")
    );
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_font_scale", &read["preferences"]["subtitle_font_scale"]).as_deref(),
        Some("Small")
    );
    assert_eq!(stored()["subtitle_background_color"], "#000000CC");
    assert_eq!(stored()["subtitle_text_color"], "#F5C542");
    assert_eq!(stored()["subtitle_font_scale"], 0.8);

    let next = save(read["revision"].as_u64().unwrap(), read["preferences"].clone()).await;
    assert_eq!(stored()["subtitle_background_color"], "#BF000000");
    assert_eq!(stored()["subtitle_text_color"], "#FFE16B");
    assert_eq!(stored()["subtitle_font_scale"], 0.75);

    let mut black = next["preferences"].clone();
    black["subtitle_background_color"] = json!("#000000");
    let black_saved = save(next["revision"].as_u64().unwrap(), black).await;
    let (_, read) = request(&app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(read["preferences"]["subtitle_background_color"], "#FF000000");
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_background_color", &read["preferences"]["subtitle_background_color"]).as_deref(),
        Some("100%")
    );
    assert_eq!(stored()["subtitle_background_color"], "#000000");

    let mut other = black_saved["preferences"].clone();
    other["subtitle_background_color"] = json!("#80000000");
    other["subtitle_text_color"] = json!("#7AE0EC");
    other["subtitle_font_scale"] = json!(1.25);
    other["subtitle_edge_style"] = json!("shadow");
    other["subtitle_lift"] = json!(20);
    let other_saved = save(black_saved["revision"].as_u64().unwrap(), other).await;
    let (_, read) = request(&app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(read["preferences"]["subtitle_background_color"], "#80000000");
    assert_eq!(read["preferences"]["subtitle_text_color"], "#7AE0EC");
    assert_eq!(read["preferences"]["subtitle_font_scale"], 1.25);
    assert_eq!(read["preferences"]["subtitle_edge_style"], "shadow");
    assert_eq!(read["preferences"]["subtitle_lift"], 20);
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_background_color", &read["preferences"]["subtitle_background_color"]).as_deref(),
        Some("50%")
    );
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_text_color", &read["preferences"]["subtitle_text_color"]).as_deref(),
        Some("Blue")
    );
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_font_scale", &read["preferences"]["subtitle_font_scale"]).as_deref(),
        Some("Large")
    );
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_edge_style", &read["preferences"]["subtitle_edge_style"]).as_deref(),
        Some("Shadow")
    );
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_lift", &read["preferences"]["subtitle_lift"]).as_deref(),
        Some("High")
    );

    let mut custom = other_saved["preferences"].clone();
    custom["subtitle_text_color"] = json!("#123456");
    let custom_saved = save(other_saved["revision"].as_u64().unwrap(), custom).await;
    let (_, read) = request(&app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(read["preferences"]["subtitle_text_color"], "#123456");
    assert_eq!(
        selected_choice_label(&read["controls"], "subtitle_text_color", &read["preferences"]["subtitle_text_color"]),
        None
    );
    assert_eq!(stored()["subtitle_text_color"], "#123456");
    assert_eq!(custom_saved["preferences"]["subtitle_text_color"], "#123456");
}

fn profile_card(list: &Value, id: &str) -> Value {
    list["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("profile {id} missing from {list}"))
}

#[tokio::test]
async fn incomplete_profile_setup_shows_in_cards_and_clears_once_completed() {
    let app = fixture();
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "UPDATE profiles SET presentation_complete=0 WHERE id=1;
             UPDATE auth_sessions SET profile_id=NULL WHERE id='s1';",
        )
        .unwrap();
    let (status, list) =
        request(&app, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(profile_card(&list, "1")["setup_complete"], false);
    let (_, me) = request(&app, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(me["profile_setup_required"], true);
    let (status, updated) = request(
        &app,
        "member-token-1",
        "PATCH",
        "/api/profiles/1",
        json!({"name":"Owned","avatar_style":"critters","avatar_choice":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["setup_complete"], true);
    let (_, list) =
        request(&app, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(profile_card(&list, "1")["setup_complete"], true);
    let (_, me) = request(&app, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    assert_eq!(me["profile_setup_required"], false);
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE auth_sessions SET profile_id=1 WHERE id='s1'", [])
        .unwrap();
    let (_, config) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/integrations",
        Value::Null,
    )
    .await;
    assert_eq!(config["configuration"]["setup_complete"], true);
}

#[tokio::test]
async fn engine_catalog_choice_round_trips_to_the_account_api() {
    let app = fixture();
    let (status, created) = request(
        &app,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Catalog","avatar_style":"disney","avatar_choice":3}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let disney = "/api/avatars/1/disney-3.png";
    assert_eq!(created["avatar_style"], "disney");
    assert_eq!(created["avatar_choice"], 3);
    assert_eq!(created["avatar_url"], disney);
    assert_eq!(created["avatar_id"], Value::Null);
    let (_, me) = request(&app, "member-token-1", "GET", "/api/auth/me", Value::Null).await;
    let account = profile_card(&me, &id);
    assert_eq!(account["avatar_style"], "disney");
    assert_eq!(account["avatar_choice"], 3);
    assert_eq!(account["avatar_url"], disney);

    let (status, updated) = request(
        &app,
        "member-token-1",
        "PATCH",
        &format!("/api/profiles/{id}"),
        json!({"avatar_style":"moods","avatar_choice":48}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Catalog");
    assert_eq!(updated["avatar_style"], "moods");
    assert_eq!(updated["avatar_choice"], 48);
    let moods = "/api/avatars/1/moods-48.png";
    assert_eq!(updated["avatar_url"], moods);
    let (status, updated) = request(
        &app,
        "member-token-1",
        "PATCH",
        &format!("/api/profiles/{id}"),
        json!({"avatar_choice":7}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["avatar_style"], "moods");
    assert_eq!(updated["avatar_choice"], 7);
    let (_, list) = request(&app, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(profile_card(&list, &id), updated);
    let (_, bootstrap) =
        request(&app, "member-token-1", "GET", "/api/bootstrap", Value::Null).await;
    assert_eq!(profile_card(&bootstrap["profile_management"], &id), updated);
    assert_eq!(
        profile_card(&bootstrap["identity"], &id)["avatar_choice"],
        7
    );
}

#[tokio::test]
async fn account_catalog_choice_projects_on_the_engine_route_and_outranks_legacy_ids() {
    let app = fixture();
    let (status, legacy) = request(
        &app,
        "member-token-1",
        "PATCH",
        "/api/profiles/1",
        json!({"avatar_id":"vynxc"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(legacy["avatar_id"], "vynxc");
    assert_eq!(legacy["avatar_style"], "critters");
    assert_eq!(legacy["avatar_choice"], Value::Null);
    assert!(legacy["avatar_url"].as_str().is_some_and(|u| !u.is_empty()));

    auth::update_profile(
        &app.db.lock().unwrap(),
        1,
        1,
        &json!({"avatar_style":"princesses","avatar_choice":2}),
    )
    .unwrap();
    let princess = "/api/avatars/1/princesses-2.png";
    let (_, list) = request(&app, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    let card = profile_card(&list, "1");
    assert_eq!(card["avatar_style"], "princesses");
    assert_eq!(card["avatar_choice"], 2);
    assert_eq!(card["avatar_url"], princess);
    assert_eq!(card["avatar_id"], Value::Null, "catalog choice wins");
    let (_, config) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/integrations",
        Value::Null,
    )
    .await;
    assert_eq!(config["configuration"]["avatar_id"], Value::Null);

    for body in [json!({"avatar_id":"zayne"}), json!({"name":"Renamed"})] {
        let (status, card) =
            request(&app, "member-token-1", "PATCH", "/api/profiles/1", body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}: {card}");
        assert_eq!(card["avatar_id"], Value::Null, "{body}");
        assert_eq!(card["avatar_style"], "princesses", "{body}");
        assert_eq!(card["avatar_choice"], 2, "{body}");
    }

    let stored = || -> Option<String> {
        app.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT avatar_id FROM engine_profile_presentation WHERE profile_id=1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(stored().as_deref(), Some("zayne"));

    let (status, catalog) = request(
        &app,
        "member-token-1",
        "PATCH",
        "/api/profiles/1",
        json!({"avatar_style":"villains","avatar_choice":12}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert_eq!(catalog["avatar_id"], Value::Null);
    assert_eq!(catalog["avatar_choice"], 12);
    assert_eq!(stored(), None);
}

#[tokio::test]
async fn engine_profile_route_rejects_invalid_catalog_choices() {
    let app = fixture();
    let (_, before) = request(&app, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    for body in [
        json!({"avatar_style":"unknown-world","avatar_choice":1}),
        json!({"avatar_style":42}),
        json!({"avatar_style":null}),
        json!({"avatar_choice":0}),
        json!({"avatar_choice":49}),
        json!({"avatar_choice":"3"}),
        json!({"avatar_choice":null}),
        json!({"avatar_style":"princesses","avatar_choice":11}),
        json!({"avatar_id":"vynxc","avatar_style":"moods","avatar_choice":1}),
        json!({"name":"Extra","avatar_style":"moods","avatar_choice":1,"setup_complete":true}),
    ] {
        let (status, error) =
            request(&app, "member-token-1", "PATCH", "/api/profiles/1", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {error}");
        let mut create = body.clone();
        create["name"] = json!("Rejected");
        let (status, error) =
            request(&app, "member-token-1", "POST", "/api/profiles", create.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{create}: {error}");
    }
    let (_, after) = request(&app, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    assert_eq!(before, after);
}

#[tokio::test]
async fn profile_configuration_projects_the_account_catalog_avatar() {
    let app = fixture();
    let configuration = || async {
        let (status, body) = request(
            &app,
            "member-token-1",
            "GET",
            "/api/profiles/1/integrations",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["configuration"].clone()
    };
    let avatar = |config: &Value| {
        (
            config["avatar_id"].clone(),
            config["avatar_style"].clone(),
            config["avatar_choice"].clone(),
        )
    };
    assert_eq!(
        avatar(&configuration().await),
        (Value::Null, json!("critters"), Value::Null)
    );

    let (status, body) = request(
        &app,
        "member-token-1",
        "PATCH",
        "/api/profiles/1",
        json!({"avatar_id":"vynxc"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        avatar(&configuration().await),
        (json!("vynxc"), json!("critters"), Value::Null)
    );

    auth::update_profile(
        &app.db.lock().unwrap(),
        1,
        1,
        &json!({"avatar_style":"princesses","avatar_choice":2}),
    )
    .unwrap();
    assert_eq!(
        avatar(&configuration().await),
        (Value::Null, json!("princesses"), json!(2))
    );

    let (status, body) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/integrations",
        json!({"revision":0,"browsing_plugin":"stremio","assignments":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        avatar(&body["configuration"]),
        (Value::Null, json!("princesses"), json!(2))
    );
    auth::update_profile(
        &app.db.lock().unwrap(),
        1,
        1,
        &json!({"avatar_style":"moods","avatar_choice":48}),
    )
    .unwrap();
    assert_eq!(
        avatar(&configuration().await),
        (Value::Null, json!("moods"), json!(48))
    );
}

#[tokio::test]
async fn configurations_stored_before_the_avatar_catalog_keep_loading() {
    let app = fixture();
    auth::update_profile(
        &app.db.lock().unwrap(),
        1,
        1,
        &json!({"avatar_style":"villains","avatar_choice":12}),
    )
    .unwrap();
    let legacy = json!({
        "scope":{"connection_id":"server","account_id":"1","profile_id":"1","revision":1},
        "mode":"Server",
        "name":"Stale name",
        "avatar_id":null,
        "browsing_plugin":"stremio",
        "assignments":[]
    });
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO engine_profile_configuration VALUES(1,1,1,?1)",
            [legacy.to_string()],
        )
        .unwrap();
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/integrations",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let configuration = &body["configuration"];
    assert_eq!(configuration["scope"]["revision"], 1);
    assert_eq!(configuration["avatar_style"], "villains");
    assert_eq!(configuration["avatar_choice"], 12);
    assert_ne!(configuration["name"], "Stale name");
}

fn avatar_urls(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "avatar_url" {
                    found.push(value.as_str().unwrap_or_default().to_owned());
                }
                avatar_urls(value, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| avatar_urls(item, found)),
        _ => {}
    }
}

#[tokio::test]
async fn avatar_urls_stay_on_the_server_and_profiles_carry_the_catalog() {
    use tower::ServiceExt;
    let app = fixture();
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE profiles SET avatar_seed='5d41402abc4b2a76b9719d911017c592' WHERE id=1", [])
        .unwrap();
    for body in [
        json!({"name":"Character","avatar_style":"villains","avatar_choice":12}),
        json!({"name":"Generated","avatar_style":"notionists","avatar_choice":48}),
        json!({"name":"No pick"}),
    ] {
        let (status, created) =
            request(&app, "member-token-1", "POST", "/api/profiles", body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
    }
    let (_, list) = request(&app, "member-token-1", "GET", "/api/profiles", Value::Null).await;
    let catalog = &list["avatar_catalog"];
    assert_eq!(catalog["version"], 1, "{catalog}");
    let worlds = catalog["worlds"].as_array().unwrap();
    assert_eq!(worlds.len(), viptv_engine::profile::AVATAR_WORLDS.len());
    assert_eq!(worlds[4], json!({"id":"critters","name":"Creatures","count":48}));
    assert_eq!(
        worlds.iter().map(|w| w["count"].as_u64().unwrap()).sum::<u64>(),
        624
    );
    assert_eq!(profile_card(&list, "1")["avatar_url"], "/api/avatars/1/critters-1.png");
    let mut urls = Vec::new();
    for path in ["/api/profiles", "/api/auth/me", "/api/bootstrap"] {
        let (status, body) = request(&app, "member-token-1", "GET", path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        avatar_urls(&body, &mut urls);
    }
    assert!(urls.len() >= 4, "{urls:?}");
    for url in &urls {
        assert!(url.starts_with("/api/avatars/") && !url.contains("//"), "{url}");
        let response = router(app.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(url)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{url}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
    }
    for missing in [
        "/api/avatars/0/critters-1.png",
        "/api/avatars/1/critters-49.png",
        "/api/avatars/1/..%2Fcatalog.json",
    ] {
        let response = router(app.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(missing)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{missing}");
    }
}
