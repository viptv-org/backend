use crate::CoreError;

#[cfg(all(feature = "os-secrets", target_os = "macos"))]
use super::{SecretStore, SystemSecrets};
#[cfg(all(feature = "os-secrets", target_os = "macos"))]
use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
#[cfg(all(feature = "os-secrets", target_os = "macos"))]
use security_framework::passwords::delete_generic_password;
#[cfg(all(feature = "os-secrets", target_os = "macos"))]
use std::sync::Mutex;

#[cfg(all(feature = "os-secrets", target_os = "macos"))]
const SERVICE: &str = "org.viptv.experiment";
const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

#[cfg(all(feature = "os-secrets", target_os = "macos"))]
// SecKeychainSetUserInteractionAllowed is process-global, so serialize callers while it is disabled.
static KEYCHAIN_LOCK: Mutex<()> = Mutex::new(());

#[cfg(all(feature = "os-secrets", target_os = "macos"))]
fn with_no_user_interaction<T>(
    op: impl FnOnce() -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let _guard = KEYCHAIN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _no_ui = SecKeychain::disable_user_interaction().map_err(|_| CoreError::Bridge)?;
    op()
}

fn validate_key(key: &str) -> Result<(), CoreError> {
    // Empty account strings act as wildcards in macOS Keychain lookups.
    if key.is_empty() {
        Err(CoreError::Bridge)
    } else {
        Ok(())
    }
}

fn get_with(
    key: &str,
    find: impl FnOnce() -> Result<Vec<u8>, i32>,
) -> Result<Option<String>, CoreError> {
    validate_key(key)?;
    match find() {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| CoreError::Bridge),
        Err(ERR_SEC_ITEM_NOT_FOUND) => Ok(None),
        Err(_) => Err(CoreError::Bridge),
    }
}

fn put_with(
    key: &str,
    mut add: impl FnMut() -> Result<(), i32>,
    update: impl FnOnce() -> Result<(), i32>,
    delete: impl FnOnce() -> Result<(), i32>,
) -> Result<(), CoreError> {
    validate_key(key)?;
    match add() {
        Ok(()) => Ok(()),
        Err(ERR_SEC_DUPLICATE_ITEM) => match update() {
            Ok(()) => Ok(()),
            Err(_) => {
                match delete() {
                    Ok(()) | Err(ERR_SEC_ITEM_NOT_FOUND) => {}
                    Err(_) => return Err(CoreError::Bridge),
                }
                add().map_err(|_| CoreError::Bridge)
            }
        },
        Err(_) => Err(CoreError::Bridge),
    }
}

fn remove_with(key: &str, delete: impl FnOnce() -> Result<(), i32>) -> Result<(), CoreError> {
    validate_key(key)?;
    match delete() {
        Ok(()) | Err(ERR_SEC_ITEM_NOT_FOUND) => Ok(()),
        Err(_) => Err(CoreError::Bridge),
    }
}

#[cfg(all(feature = "os-secrets", target_os = "macos"))]
impl SecretStore for SystemSecrets {
    fn get(&self, key: String) -> Result<Option<String>, CoreError> {
        with_no_user_interaction(|| {
            let keychain = SecKeychain::default_for_domain(SecPreferencesDomain::User)
                .map_err(|_| CoreError::Bridge)?;
            get_with(&key, || {
                keychain
                    .find_generic_password(SERVICE, &key)
                    .map(|(bytes, _)| bytes.to_owned())
                    .map_err(|err| err.code())
            })
        })
    }

    fn put(&self, key: String, value: String) -> Result<(), CoreError> {
        with_no_user_interaction(|| {
            let keychain = SecKeychain::default_for_domain(SecPreferencesDomain::User)
                .map_err(|_| CoreError::Bridge)?;
            put_with(
                &key,
                || {
                    keychain
                        .add_generic_password(SERVICE, &key, value.as_bytes())
                        .map_err(|err| err.code())
                },
                || {
                    let (_, mut item) = keychain
                        .find_generic_password(SERVICE, &key)
                        .map_err(|err| err.code())?;
                    item.set_password(value.as_bytes()).map_err(|err| err.code())
                },
                || delete_generic_password(SERVICE, &key).map_err(|err| err.code()),
            )
        })
    }

    fn remove(&self, key: String) -> Result<(), CoreError> {
        with_no_user_interaction(|| {
            remove_with(&key, || {
                delete_generic_password(SERVICE, &key).map_err(|err| err.code())
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
    const ERR_SEC_AUTH_FAILED: i32 = -25293;

    #[test]
    fn get_maps_missing_entry_to_none_and_interaction_required_to_error() {
        assert_eq!(
            get_with("remote-session-v1", || Ok(b"token".to_vec())).unwrap(),
            Some("token".to_string())
        );
        assert_eq!(
            get_with("remote-session-v1", || Err(ERR_SEC_ITEM_NOT_FOUND)).unwrap(),
            None
        );
        assert!(matches!(
            get_with("remote-session-v1", || Err(ERR_SEC_INTERACTION_NOT_ALLOWED)),
            Err(CoreError::Bridge)
        ));
        assert!(matches!(
            get_with("", || panic!("empty key must be rejected")),
            Err(CoreError::Bridge)
        ));
    }

    #[test]
    fn put_adds_or_updates_in_place_when_accessible() {
        let adds = Cell::new(0);
        put_with(
            "remote-session-v1",
            || {
                adds.set(adds.get() + 1);
                Ok(())
            },
            || panic!("fresh add should not update"),
            || panic!("fresh add should not delete"),
        )
        .unwrap();
        assert_eq!(adds.get(), 1);

        let updated = Cell::new(false);
        put_with(
            "remote-session-v1",
            || Err(ERR_SEC_DUPLICATE_ITEM),
            || {
                updated.set(true);
                Ok(())
            },
            || panic!("in-place update should not delete"),
        )
        .unwrap();
        assert!(updated.get());
    }

    #[test]
    fn put_replaces_stale_unreadable_duplicate_without_prompting() {
        let adds = Cell::new(0);
        let deleted = Cell::new(false);
        put_with(
            "remote-session-v1",
            || {
                let n = adds.get() + 1;
                adds.set(n);
                if n == 1 {
                    Err(ERR_SEC_DUPLICATE_ITEM)
                } else {
                    Ok(())
                }
            },
            || Err(ERR_SEC_INTERACTION_NOT_ALLOWED),
            || {
                deleted.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(adds.get(), 2);
        assert!(deleted.get());
    }

    #[test]
    fn put_fails_promptly_when_keychain_is_locked() {
        assert!(matches!(
            put_with(
                "remote-session-v1",
                || Err(ERR_SEC_INTERACTION_NOT_ALLOWED),
                || panic!("locked add should not update"),
                || panic!("locked add should not delete"),
            ),
            Err(CoreError::Bridge)
        ));
        assert!(matches!(
            put_with(
                "remote-session-v1",
                || Err(ERR_SEC_DUPLICATE_ITEM),
                || Err(ERR_SEC_AUTH_FAILED),
                || Err(ERR_SEC_INTERACTION_NOT_ALLOWED),
            ),
            Err(CoreError::Bridge)
        ));
        assert!(matches!(
            put_with(
                "",
                || panic!("empty key must be rejected"),
                || panic!("empty key must be rejected"),
                || panic!("empty key must be rejected"),
            ),
            Err(CoreError::Bridge)
        ));
    }

    #[test]
    fn remove_treats_missing_item_as_ok_and_locked_as_error() {
        remove_with("remote-session-v1", || Ok(())).unwrap();
        remove_with("remote-session-v1", || Err(ERR_SEC_ITEM_NOT_FOUND)).unwrap();
        assert!(matches!(
            remove_with("remote-session-v1", || Err(ERR_SEC_INTERACTION_NOT_ALLOWED)),
            Err(CoreError::Bridge)
        ));
        assert!(matches!(
            remove_with("", || panic!("empty key must be rejected")),
            Err(CoreError::Bridge)
        ));
    }
}
