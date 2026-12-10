use super::*;

#[tokio::test]
async fn unspecified_episode_containers_use_transport_route_not_live_kind() {
    let mut s = service();
    let p = add_provider(&s);
    let id = insert_candidate(&s, p, "9562", "series");
    s.override_match(json!({"vod_id":id,"type":"series","metadata_id":"opaque:series:bb"}))
        .unwrap();
    let info = json!({"episodes":{"1":[
        {"id":"2008185","episode_num":1,"container_extension":null},
        {"id":"2008186","episode_num":2},
        {"id":"2008187","episode_num":3,"container_extension":""},
        {"id":"2008188","episode_num":4,"container_extension":"  "},
        {"id":"2008189","episode_num":5,"container_extension":"mp4"},
        {"id":"2008190","episode_num":6,"container_extension":"mkv"},
        {"id":"2008191","episode_num":7,"container_extension":false}
    ]}});
    s.lock().unwrap().execute("INSERT INTO provider_cache(provider_id,cache_key,expires_at,payload) VALUES(?1,'get_series_info:9562',?2,?3)",params![p,crate::util::now()+300,info.to_string()]).unwrap();
    s.update(p, json!({"enable_live":false})).unwrap();
    let vault = crate::test_support::vault();
    {
        let db = s.lock().unwrap();
        db.execute_batch("CREATE TABLE provider_ownership(provider_id INTEGER PRIMARY KEY,account_id INTEGER NOT NULL)").unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(?1,1)", [p])
            .unwrap();
        let secret = vault.seal(1,"xtream",&p.to_string(),json!({"url":"https://example.com/base/","username":"user","password":"SUPER_SECRET"}).to_string().as_bytes()).unwrap();
        db.execute(
            "INSERT INTO provider_credentials_v2 VALUES(?1,1,?2)",
            params![p, secret],
        )
        .unwrap();
        db.execute(
            "UPDATE providers SET url='',username='',password='',credentials_version=1 WHERE id=?1",
            [p],
        )
        .unwrap();
        use sha2::{Digest, Sha256};
        let record = format!("{p}:{:x}", Sha256::digest(b"get_series_info:9562"));
        let payload = vault
            .seal(1, "xtream-cache", &record, info.to_string().as_bytes())
            .unwrap();
        db.execute(
            "UPDATE provider_cache SET payload=?2 WHERE provider_id=?1",
            params![p, payload],
        )
        .unwrap();
    }
    s.vault = Some(vault);
    for (episode, stream, ext) in [
        (1, "2008185", "ts"),
        (2, "2008186", "ts"),
        (3, "2008187", "ts"),
        (4, "2008188", "ts"),
        (5, "2008189", "mp4"),
        (6, "2008190", "mkv"),
        (7, "2008191", "mp4"),
    ] {
        let request = json!({"type":"series","id":format!("opaque:series:bb:1:{episode}")});
        let rows = s.streams(request).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/series/user/SUPER_SECRET/{stream}.{ext}")));
    }
    let movie =
        candidate_from_json(p, "movie", &json!({"stream_id":2318,"name":"Inception"})).unwrap();
    assert_eq!(movie.extension, "mp4");
    assert!(s.resolve_candidate(movie, 0, 0).await.unwrap()[0]["url"]
        .as_str()
        .unwrap()
        .ends_with("/movie/user/SUPER_SECRET/2318.mp4"));
    s.lock()
        .unwrap()
        .execute(
            "UPDATE providers SET enable_live=1,enable_series=0 WHERE id=?1",
            [p],
        )
        .unwrap();
    assert!(s
        .streams(json!({"type":"series","id":"opaque:series:bb:1:1"}))
        .await
        .unwrap()
        .is_empty());
    assert!(s.acquire_playback_for_kind(p, "series").await.is_err());
}

#[tokio::test]
async fn movie_vod_sources_are_resolved_through_lazy_title_and_year_enrichment() {
    let mut s = service();
    let p = add_provider(&s);
    s.lock()
        .unwrap()
        .execute(
            "INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,extension) VALUES(?1,?2,'2318','movie','Inception (2010)','inception','mp4')",
            params![format!("iptv:{p}:movie:2318"), p],
        )
        .unwrap();
    let info = json!({"info":{"name":"Inception (2010)","year":2010}});
    s.lock()
        .unwrap()
        .execute(
            "INSERT INTO provider_cache(provider_id,cache_key,expires_at,payload) VALUES(?1,'get_vod_info:2318',?2,?3)",
            params![p, crate::util::now() + 300, info.to_string()],
        )
        .unwrap();
    let vault = crate::test_support::vault();
    {
        let db = s.lock().unwrap();
        db.execute_batch(
            "CREATE TABLE provider_ownership(provider_id INTEGER PRIMARY KEY,account_id INTEGER NOT NULL)",
        )
        .unwrap();
        db.execute("INSERT INTO provider_ownership VALUES(?1,1)", [p])
            .unwrap();
        let secret = vault
            .seal(
                1,
                "xtream",
                &p.to_string(),
                json!({"url":"https://example.com/base/","username":"user","password":"SUPER_SECRET"})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        db.execute(
            "INSERT INTO provider_credentials_v2 VALUES(?1,1,?2)",
            params![p, secret],
        )
        .unwrap();
        db.execute(
            "UPDATE providers SET url='',username='',password='',credentials_version=1 WHERE id=?1",
            [p],
        )
        .unwrap();
        use sha2::{Digest, Sha256};
        let record = format!("{p}:{:x}", Sha256::digest(b"get_vod_info:2318"));
        let payload = vault
            .seal(1, "xtream-cache", &record, info.to_string().as_bytes())
            .unwrap();
        db.execute(
            "UPDATE provider_cache SET payload=?2 WHERE provider_id=?1",
            params![p, payload],
        )
        .unwrap();
    }
    s.vault = Some(vault);
    let rows = s
        .streams(json!({"type":"movie","id":"tt1375666","name":"Inception","year":2010,"imdb_id":"tt1375666"}))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0]["url"]
        .as_str()
        .unwrap()
        .ends_with("/movie/user/SUPER_SECRET/2318.mp4"));
    assert!(s
        .streams(json!({"type":"movie","id":"tt9999999","name":"Unrelated","year":2010}))
        .await
        .unwrap()
        .is_empty());
}

#[test]
fn normalization_is_conservative_and_unicode_aware() {
    assert_eq!(normalize("  Amélie: THE   Film! "), "amelie the film");
    assert_eq!(title_year("Amélie (2001)"), ("Amélie".into(), Some(2001)));
    assert_eq!(title_year("Amélie [2001]"), ("Amélie".into(), Some(2001)));
    assert_eq!(title_year("Amélie 2001"), ("Amélie".into(), Some(2001)));
    assert_eq!(title_year("2001"), ("2001".into(), None));
    assert_ne!(normalize("Film 4K"), normalize("Film"));
    assert_eq!(
        title_year("Film (Extended)"),
        ("Film (Extended)".into(), None)
    );
}

#[test]
fn metadata_ids_take_priority_and_conflicts_do_not_title_match() {
    let c =
        candidate(json!({"stream_id":10,"name":"Other (1999)","imdb_id":"tt1234567","tmdb":42}));
    let cs = vec![c];
    assert_eq!(
        select_candidates(&cs, &request(json!({"id":"tt1234567"}))).len(),
        1
    );
    assert_eq!(
        select_candidates(&cs, &request(json!({"id":"tmdb:42"}))).len(),
        1
    );
    assert_eq!(
        select_candidates(
            &cs,
            &request(json!({"id":"tt7654321","name":"Other","year":1999}))
        )
        .len(),
        0
    );
}
#[test]
fn fallback_requires_both_title_and_year() {
    let cs = vec![candidate(json!({"stream_id":"10","name":"Amélie (2001)"}))];
    assert_eq!(
        select_candidates(
            &cs,
            &request(json!({"id":"tt1234567","name":"Amelie","year":"2001"}))
        )
        .len(),
        1
    );
    for v in [
        json!({"id":"tt1234567","name":"Amelie"}),
        json!({"id":"tt1234567","name":"Amelie","year":2005}),
        json!({"id":"tt1234567","name":"Amelie 4K","year":2001}),
    ] {
        assert!(select_candidates(&cs, &request(v)).is_empty());
    }
    // Release and premiere years can differ by one between metadata sources.
    assert_eq!(
        select_candidates(
            &cs,
            &request(json!({"id":"tt1234567","name":"Amelie","year":2002}))
        )
        .len(),
        1
    );
}
#[test]
fn overrides_are_authoritative_and_type_checked() {
    let s = service();
    let p = add_provider(&s);
    let id = insert_candidate(&s, p, "10", "movie");
    assert_eq!(s.matches().unwrap().as_array().unwrap().len(), 1);
    assert!(s
        .override_match(json!({"vod_id":id,"metadata_id":"tt1234567","type":"series"}))
        .is_err());
    s.override_match(json!({"vod_id":id,"metadata_id":"imdb:tt1234567","type":"movie"}))
        .unwrap();
    let cs = s.candidates(Some("movie")).unwrap();
    assert_eq!(
        select_candidates(&cs, &request(json!({"id":"tt1234567"}))).len(),
        1
    );
    assert!(select_candidates(
        &cs,
        &request(json!({"id":"tt7654321","name":"Amelie","year":2001}))
    )
    .is_empty());
    assert!(s.matches().unwrap().as_array().unwrap().is_empty());
}

#[test]
fn credential_path_segments_are_encoded() {
    let p = Provider {
        id: 1,
        name: "p".into(),
        url: "https://example.com/prefix/player_api.php".into(),
        username: "a/b".into(),
        password: "p?# /".into(),
        sealed: None,
    };
    let url = media_url(&p.url, &p.username, &p.password, "movie", "12", "mkv").unwrap();
    assert_eq!(
        url,
        "https://example.com/prefix/movie/a%2Fb/p%3F%23%20%2F/12.mkv"
    );
    assert!(media_url(&p.url, &p.username, &p.password, "movie", "../evil", "mp4").is_err());
    assert_eq!(extension(Some("../../evil")), "mp4");
}
#[test]
fn series_episode_ids_support_namespaces_and_reject_conflicts() {
    let r = request(json!({"type":"series","id":"tmdb:42:0:3"}));
    assert!(r.ids.contains("tmdb:42"));
    assert_eq!((r.season, r.episode), (Some(0), Some(3)));
    assert!(MatchRequest::parse(&json!({"id":"tt1234567:1:2","season":3}), "series").is_err());
    assert!(MatchRequest::parse(&json!({"id":"tt1234567:1:2","season":-1}), "series").is_err());
    assert!(MatchRequest::parse(&json!({"id":"tt1234567","episode":"invalid"}), "series").is_err());
    let r = request(json!({"type":"series","id":"tmdb:42","season":1,"episode":2}));
    assert!(r.ids.contains("tmdb:42"));
}
#[test]
fn lazy_episode_selection_uses_numbers_not_array_position() {
    let v = json!({"episodes":{"1":[{"id":91,"episode_num":2,"season":1},{"id":90,"episode_num":1},{"id":92,"episode_num":2,"season":2}],"2":[{"id":100,"episode_num":2}]}});
    let rows = episode_rows(&v, 1, 2);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], 91);
    assert!(episode_rows(&v, 3, 1).is_empty());
    let v = json!({"episodes":[{"id":5,"episode_num":"3","season":"0"}]});
    assert_eq!(episode_rows(&v, 0, 3).len(), 1);
}
#[test]
fn epg_decoding_and_timestamps_are_safe() {
    assert_eq!(decode_epg(Some(&json!("TmV3cw=="))), "News");
    assert_eq!(decode_epg(Some(&json!("Breaking news!"))), "Breaking news!");
    assert_eq!(decode_epg(None), "");
    assert_eq!(timestamp(&json!("1700000000")), Some(1700000000));
    assert_eq!(timestamp(&json!(-1)), None);
}

#[test]
fn lazy_detail_validation_rejects_mismatches_and_preserves_known_evidence() {
    let c = candidate(json!({"stream_id":2318,"name":"Inception"}));
    for detail in [
        json!({"info": []}),
        json!({"info":{"releasedate":"2010-07-15"}}),
        json!({"info":{"name":"Inception","releasedate":"2010-99-99"}}),
        json!({"info":{"name":"Inception","releasedate":"2010-07-15","year":2011}}),
        json!({"info":{"name":"Inception","tmdb_id":"not-an-id"}}),
        json!({"info":{"name":"Inception"},"movie_data":{"name":"Another movie"}}),
        json!({"info":{"name":"Inception"},"movie_data":{"stream_id":999}}),
        json!({"info":{"name":"Inception"},"movie_data":[]}),
    ] {
        assert!(validated_details(&c, &detail).is_none(), "{detail}");
    }
    let known = candidate(json!({"stream_id":2318,"name":"Inception","year":2011,"tmdb_id":999}));
    assert!(validated_details(
        &known,
        &json!({"info":{"name":"Inception","releasedate":"2010-07-15","tmdb_id":27205}})
    )
    .is_none());
    let empty = candidate(json!({"stream_id":2318,"name":""}));
    assert!(validated_details(&empty, &json!({"info":{"name":"Inception","year":2010}})).is_none());
}

#[test]
fn bilingual_provider_titles_are_discoverable_by_their_alias() {
    let s = service();
    let p = add_provider(&s);
    let id = format!("iptv:{p}:series:77");
    s.lock()
        .unwrap()
        .execute(
            "INSERT INTO provider_vod(id,provider_id,stream_id,kind,name,normalized,year,extension,alternates) VALUES(?1,?2,'77','series','Ataque a los Titanes / Attack on Titan','ataque a los titanes',2019,'mkv','[\"attack on titan\"]')",
            params![id, p],
        )
        .unwrap();
    let request = request(json!({"type":"series","id":"tt2560140","name":"Attack on Titan","year":2020}));
    let candidates = s.candidates_filtered(Some("series"), Some(&request)).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(select_candidates(&candidates, &request).len(), 1);
}

#[test]
fn episode_resolution_rejects_a_season_the_provider_does_not_have() {
    let candidate = candidate(json!({"stream_id":9,"name":"Kim Possible"}));
    let info = json!({"episodes":{
        "2":[{"id":"201","season":2,"episode_num":1,"title":"Kim Possible - S02E01 - Naked Genius",
              "info":{"releasedate":"2003-07-18",
                      "video":{"width":1920,"height":1080,"codec_name":"h264"},
                      "audio":{"codec_name":"aac","tags":{"language":"spa"}}}},
             {"id":"202","season":2,"episode_num":2,"title":"Kim Possible - S02E02 - Grudge Match"}]
    }});
    let mut request = MatchRequest::parse(
        &json!({"type":"series","id":"tt0278866","season":2,"episode":1,"episode_title":"Naked Genius","episode_air_date":"2003-07-18"}),
        "series",
    )
    .unwrap();
    request.year = Some(2002);
    let target = EpisodeTarget::from_request(&request).unwrap();
    let rows = resolve_episodes(&info, &target);
    assert_eq!(rows.len(), 1);
    let facts = episode_facts(rows[0].row, &candidate_facts(&candidate));
    assert_eq!(facts.quality_height, Some(1080));
    assert_eq!(facts.audio_languages, vec!["es".to_string()]);
    assert_eq!(facts.video_codec.as_deref(), Some("AVC"));

    let missing = MatchRequest::parse(
        &json!({"type":"series","id":"tt0278866","season":1,"episode":1}),
        "series",
    )
    .unwrap();
    assert!(resolve_episodes(&info, &EpisodeTarget::from_request(&missing).unwrap()).is_empty());
}
