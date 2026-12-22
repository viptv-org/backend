use super::*;
use serde_json::Value;

#[derive(Default)]
struct NoSecrets;
impl SecretStore for NoSecrets {
    fn get(&self, _: String) -> Result<Option<String>, CoreError> {
        Ok(None)
    }
    fn put(&self, _: String, _: String) -> Result<(), CoreError> {
        Ok(())
    }
    fn remove(&self, _: String) -> Result<(), CoreError> {
        Ok(())
    }
}

fn database() -> String {
    std::env::temp_dir()
        .join(format!("viptv-profile-setup-{}", uuid::Uuid::new_v4()))
        .join("local.sqlite")
        .to_string_lossy()
        .into()
}

fn engine(path: &str) -> LocalEngine {
    LocalEngine::without_default_addons(path.into(), Arc::new(NoSecrets)).unwrap()
}

fn card(engine: &LocalEngine, id: &str) -> Value {
    let cards: Vec<Value> = serde_json::from_str(&engine.profile_cards().unwrap()).unwrap();
    cards.into_iter().find(|card| card["id"] == id).unwrap()
}

#[test]
fn first_run_profile_requires_setup_until_an_avatar_is_chosen() {
    let path = database();
    let engine = engine(&path);
    assert!(engine.profile_setup_required().unwrap());
    assert_eq!(card(&engine, "default")["setup_complete"], false);
    engine
        .rename_profile("default".into(), "Sam".into(), String::new())
        .unwrap();
    assert!(engine.profile_setup_required().unwrap());
    engine
        .set_profile_avatar_choice("default".into(), "pixel-art".into(), 7, String::new())
        .unwrap();
    assert!(!engine.profile_setup_required().unwrap());
    let card = card(&engine, "default");
    assert_eq!(card["name"], "Sam");
    assert_eq!(card["avatar_style"], "pixel-art");
    assert_eq!(card["avatar_choice"], 7);
    assert_eq!(card["setup_complete"], true);
    drop(engine);
    assert!(!self::engine(&path).profile_setup_required().unwrap());
}

#[test]
fn reopening_an_unfinished_first_run_still_requires_setup() {
    let path = database();
    drop(engine(&path));
    assert!(engine(&path).profile_setup_required().unwrap());
}

#[test]
fn create_profile_with_a_catalog_avatar_is_complete() {
    let engine = engine(&database());
    engine
        .set_profile_avatar_choice("default".into(), "critters".into(), 1, String::new())
        .unwrap();
    let created: ProfileConfiguration = serde_json::from_str(
        &engine
            .create_profile("kid".into(), "  Kid  ".into(), Some("disney".into()), Some(3))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(created.name, "Kid");
    assert_eq!(created.avatar_style.as_deref(), Some("disney"));
    assert_eq!(created.avatar_choice, Some(3));
    assert!(created.setup_complete);
    assert!(!engine.profile_setup_required().unwrap());
}

#[test]
fn create_profile_without_an_avatar_requires_setup() {
    let engine = engine(&database());
    engine
        .set_profile_avatar_choice("default".into(), "critters".into(), 1, String::new())
        .unwrap();
    engine
        .create_profile("guest".into(), "Guest".into(), None, None)
        .unwrap();
    assert_eq!(card(&engine, "guest")["setup_complete"], false);
    assert!(engine.profile_setup_required().unwrap());
}

#[test]
fn create_profile_rejects_partial_or_unknown_avatars() {
    let engine = engine(&database());
    for (style, choice) in [
        (Some("disney".to_string()), None),
        (None, Some(1)),
        (Some("disney".to_string()), Some(99)),
        (Some("unknown".to_string()), Some(1)),
    ] {
        assert!(matches!(
            engine.create_profile("kid".into(), "Kid".into(), style, choice),
            Err(CoreError::InvalidInput)
        ));
    }
    assert!(serde_json::from_str::<Vec<Value>>(&engine.profiles().unwrap()).unwrap().len() == 1);
}

#[test]
fn profile_names_allow_80_characters_like_the_server() {
    let engine = engine(&database());
    let longest = "a".repeat(80);
    let too_long = "a".repeat(81);
    engine
        .create_profile("long".into(), longest.clone(), None, None)
        .unwrap();
    assert!(matches!(
        engine.create_profile("longer".into(), too_long.clone(), None, None),
        Err(CoreError::InvalidInput)
    ));
    engine
        .rename_profile("default".into(), longest.clone(), String::new())
        .unwrap();
    assert_eq!(card(&engine, "default")["name"], longest.as_str());
    assert!(engine
        .rename_profile("default".into(), too_long, String::new())
        .is_err());
    assert!(engine
        .create_profile("blank".into(), "   ".into(), None, None)
        .is_err());
}

#[test]
fn configurations_saved_before_setup_tracking_are_complete() {
    let mut legacy = serde_json::to_value(ProfileConfiguration::local(
        "local".into(),
        "default".into(),
        "Default".into(),
    ))
    .unwrap();
    legacy.as_object_mut().unwrap().remove("setup_complete");
    let profile: ProfileConfiguration = serde_json::from_value(legacy).unwrap();
    assert!(profile.setup_complete);
}
