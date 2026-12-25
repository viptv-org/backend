use super::release_ratings::{approve, named_stack, open, second_kids, Named, SEASON};
use super::*;

async fn save(a: &App, profile: &str, card: &Value) -> (StatusCode, Value) {
    request(
        a,
        "member-token-1",
        "PUT",
        &format!("/api/profiles/{profile}/library"),
        json!({"card":card}),
    )
    .await
}

async fn library_ids(a: &App, profile: &str) -> Vec<String> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{profile}/library"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"]
        .as_array()
        .or_else(|| page["entries"].as_array())
        .unwrap()
        .iter()
        .map(|card| card["identity"]["id"].as_str().unwrap_or("").to_owned())
        .collect()
}

#[tokio::test]
async fn an_allowed_saved_season_stays_in_the_library_when_its_other_version_is_read() {
    let (a, task) = named_stack(Named::default()).await;
    let season = card_of(&catalog(&a, "series").await, SEASON);
    open(&a, &season).await;
    let child = create_kids(&a, json!({"max_age":17})).await;
    let sibling = second_kids(&a).await;
    switch(&a, &child).await;
    let (status, saved) = save(&a, &child, &season).await;
    assert_eq!(status, StatusCode::OK, "save the season: {saved}");
    let before = library_ids(&a, &child).await;
    assert!(before.contains(&SEASON.to_owned()), "the allowed season is in the library: {before:?}");
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    approve(&a, &sibling, &season).await;
    switch(&a, &child).await;
    let after = library_ids(&a, &child).await;
    assert!(after.contains(&SEASON.to_owned()), "reading the season's other version keeps it: {after:?}");
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    policy(&a, &child, json!({"enabled":true,"max_age":12})).await;
    switch(&a, &child).await;
    let limited = library_ids(&a, &child).await;
    assert!(!limited.contains(&SEASON.to_owned()), "a title above the limit stays hidden: {limited:?}");
    task.abort();
}
