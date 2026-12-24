use super::passkeys_crypto::*;
use super::*;
use axum::body::Body;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING},
};
use tower::ServiceExt;

pub(super) struct TestAuthenticator {
    key_pair: EcdsaKeyPair,
    pub_x: [u8; 32],
    pub_y: [u8; 32],
    cred_id: Vec<u8>,
    user_handle: Vec<u8>,
    rp_id: String,
    origin: String,
    sign_count: u32,
    user_verified: bool,
    backup_eligible: bool,
    backed_up: bool,
    transports: Vec<String>,
}

impl TestAuthenticator {
    pub(super) fn new(origin: &str, rp_id: &str) -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let key_pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                .unwrap();
        let pub_bytes = key_pair.public_key().as_ref();
        assert_eq!(pub_bytes.len(), 65);
        assert_eq!(pub_bytes[0], 0x04);
        let mut pub_x = [0u8; 32];
        let mut pub_y = [0u8; 32];
        pub_x.copy_from_slice(&pub_bytes[1..33]);
        pub_y.copy_from_slice(&pub_bytes[33..65]);
        let mut cred_id = vec![0u8; 32];
        ring::rand::SecureRandom::fill(&rng, &mut cred_id).unwrap();
        Self {
            key_pair,
            pub_x,
            pub_y,
            cred_id,
            user_handle: Vec::new(),
            rp_id: rp_id.to_owned(),
            origin: origin.to_owned(),
            sign_count: 0,
            user_verified: true,
            backup_eligible: true,
            backed_up: true,
            transports: vec!["internal".into(), "hybrid".into()],
        }
    }

    fn flags(&self, attested: bool) -> u8 {
        let mut f = 0x01;
        if self.user_verified {
            f |= 0x04;
        }
        if self.backup_eligible {
            f |= 0x08;
        }
        if self.backed_up {
            f |= 0x10;
        }
        if attested {
            f |= 0x40;
        }
        f
    }

    fn cose_public_key_cbor(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0xa5);
        out.extend_from_slice(&[0x01, 0x02]);
        out.extend_from_slice(&[0x03, 0x26]);
        out.extend_from_slice(&[0x20, 0x01]);
        out.extend_from_slice(&[0x21, 0x58, 32]);
        out.extend_from_slice(&self.pub_x);
        out.extend_from_slice(&[0x22, 0x58, 32]);
        out.extend_from_slice(&self.pub_y);
        out
    }

    fn cbor_bstr(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if bytes.len() < 24 {
            out.push(0x40 | bytes.len() as u8);
        } else if bytes.len() < 256 {
            out.push(0x58);
            out.push(bytes.len() as u8);
        } else {
            out.push(0x59);
            out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        }
        out.extend_from_slice(bytes);
        out
    }

    fn attestation_object_cbor(auth_data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0xa3);
        out.extend_from_slice(&[0x63, b'f', b'm', b't', 0x64, b'n', b'o', b'n', b'e']);
        out.extend_from_slice(&[0x67, b'a', b't', b't', b'S', b't', b'm', b't', 0xa0]);
        out.extend_from_slice(&[0x68, b'a', b'u', b't', b'h', b'D', b'a', b't', b'a']);
        out.extend_from_slice(&Self::cbor_bstr(auth_data));
        out
    }

    fn register(&mut self, public_key: &Value) -> Value {
        let challenge = public_key["challenge"].as_str().unwrap();
        let user_id_b64 = public_key["user"]["id"].as_str().unwrap();
        self.user_handle = URL_SAFE_NO_PAD.decode(user_id_b64.as_bytes()).unwrap();
        let client_data = serde_json::to_vec(&json!({
            "type": "webauthn.create",
            "challenge": challenge,
            "origin": self.origin,
            "crossOrigin": false,
        }))
        .unwrap();
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(&Sha256::digest(self.rp_id.as_bytes()));
        auth_data.push(self.flags(true));
        auth_data.extend_from_slice(&self.sign_count.to_be_bytes());
        auth_data.extend_from_slice(&[0u8; 16]);
        auth_data.extend_from_slice(&(self.cred_id.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(&self.cred_id);
        auth_data.extend_from_slice(&self.cose_public_key_cbor());
        let attestation = Self::attestation_object_cbor(&auth_data);
        let id = URL_SAFE_NO_PAD.encode(&self.cred_id);
        json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "clientDataJSON": URL_SAFE_NO_PAD.encode(&client_data),
                "attestationObject": URL_SAFE_NO_PAD.encode(&attestation),
                "transports": self.transports,
            }
        })
    }

    pub(super) fn authenticate(&mut self, public_key: &Value) -> Value {
        self.sign_count += 1;
        self.authenticate_with_counter(public_key, self.sign_count)
    }

    fn authenticate_with_counter(&self, public_key: &Value, counter: u32) -> Value {
        let challenge = public_key["challenge"].as_str().unwrap();
        let client_data = serde_json::to_vec(&json!({
            "type": "webauthn.get",
            "challenge": challenge,
            "origin": self.origin,
            "crossOrigin": false,
        }))
        .unwrap();
        let client_data_hash = Sha256::digest(&client_data);
        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(&Sha256::digest(self.rp_id.as_bytes()));
        auth_data.push(self.flags(false));
        auth_data.extend_from_slice(&counter.to_be_bytes());
        let mut signed_payload = auth_data.clone();
        signed_payload.extend_from_slice(&client_data_hash);
        let rng = SystemRandom::new();
        let signature = self.key_pair.sign(&rng, &signed_payload).unwrap();
        let id = URL_SAFE_NO_PAD.encode(&self.cred_id);
        json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "authenticatorData": URL_SAFE_NO_PAD.encode(&auth_data),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(&client_data),
                "signature": URL_SAFE_NO_PAD.encode(signature.as_ref()),
                "userHandle": URL_SAFE_NO_PAD.encode(&self.user_handle),
            }
        })
    }
}

pub(super) struct SessionCreds {
    access_cookie: String,
    csrf: String,
    recovery_code: String,
    account_id: i64,
    session_id: String,
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::SET_COOKIE).iter().find_map(|h| {
        let raw = h.to_str().ok()?;
        let pair = raw.split(';').next()?;
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| v.to_owned())
    })
}

async fn send_json(
    router: &Router,
    method: &str,
    path: &str,
    cookie_opt: Option<&str>,
    csrf_opt: Option<&str>,
    bearer_opt: Option<&str>,
    origin_opt: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "tv.example");
    if let Some(origin) = origin_opt {
        req = req.header(header::ORIGIN, origin);
    }
    if let Some(cookie) = cookie_opt {
        req = req.header(header::COOKIE, format!("viptv_session={cookie}"));
    }
    if let Some(csrf) = csrf_opt {
        req = req.header("x-csrf-token", csrf);
    }
    if let Some(token) = bearer_opt {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let req = if let Some(payload) = body {
        req.header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap()
    } else {
        req.body(Body::empty()).unwrap()
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}))
    };
    (status, headers, json)
}

pub(super) async fn register_account(
    router: &Router,
    username: &str,
    password: &str,
) -> SessionCreds {
    let (status, headers, body) = send_json(
        router,
        "POST",
        "/api/auth/register",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({"username": username, "name": username, "password": password})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register failed: {body}");
    SessionCreds {
        access_cookie: cookie_value(&headers, "viptv_session").unwrap(),
        csrf: body["csrf_token"].as_str().unwrap().to_owned(),
        recovery_code: body["recovery_code"].as_str().unwrap().to_owned(),
        account_id: body["account_id"].as_i64().unwrap(),
        session_id: body["session_id"].as_str().unwrap().to_owned(),
    }
}

pub(super) async fn step_up_with_password(router: &Router, creds: &SessionCreds, password: &str) {
    let (status, _, body) = send_json(
        router,
        "POST",
        "/api/auth/step-up",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"password": password})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "step-up failed: {body}");
    assert_eq!(body["method"], "password");
}

async fn step_up_with_passkey(
    router: &Router,
    creds: &SessionCreds,
    auth: &mut TestAuthenticator,
) -> (StatusCode, Value) {
    let (status, _, start) = send_json(
        router,
        "POST",
        "/api/auth/passkeys/step-up/start",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "step-up start failed: {start}");
    let assertion = auth.authenticate(&start["publicKey"]);
    let (status, _, body) = send_json(
        router,
        "POST",
        "/api/auth/passkeys/step-up/finish",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start["challenge_id"],
            "credential": assertion,
        })),
    )
    .await;
    (status, body)
}

pub(super) async fn enroll_passkey(
    router: &Router,
    creds: &SessionCreds,
    auth: &mut TestAuthenticator,
    name: Option<&str>,
) -> Value {
    let (status, _, start) = send_json(
        router,
        "POST",
        "/api/auth/passkeys/register/start",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register start failed: {start}");
    assert_eq!(
        start["publicKey"]["authenticatorSelection"]["residentKey"],
        "required"
    );
    assert_eq!(
        start["publicKey"]["authenticatorSelection"]["requireResidentKey"],
        true
    );
    assert_eq!(
        start["publicKey"]["authenticatorSelection"]["userVerification"],
        "required"
    );
    let attestation = auth.register(&start["publicKey"]);
    let mut finish_payload = json!({
        "challenge_id": start["challenge_id"],
        "credential": attestation,
    });
    if let Some(name) = name {
        finish_payload["name"] = json!(name);
    }
    let (status, _, finish) = send_json(
        router,
        "POST",
        "/api/auth/passkeys/register/finish",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(finish_payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register finish failed: {finish}");
    finish["passkey"].clone()
}

#[test]
fn rp_config_derives_rp_id_and_rejects_invalid_origins() {
    let primary = url::Url::parse("https://viptv.syek.tech").unwrap();
    let secondary = url::Url::parse("https://watch.syek.tech").unwrap();

    let default_rp = build_webauthn(&[primary.clone()], None, None, &[], None).unwrap();
    assert_eq!(default_rp.get_allowed_origins().len(), 1);

    let custom_rp = build_webauthn(
        &[primary.clone(), secondary.clone()],
        Some("syek.tech"),
        Some("VIPTV Custom"),
        &["android:apk-key-hash:AbC123_-="],
        None,
    )
    .unwrap();
    assert_eq!(custom_rp.get_allowed_origins().len(), 3);

    assert!(build_webauthn(&[primary.clone()], Some("evil.example"), None, &[], None).is_err());
    assert!(build_webauthn(&[primary.clone()], None, None, &["http://viptv.syek.tech"], None).is_err());
    assert!(build_webauthn(&[primary.clone()], None, None, &["android:apk-key-hash:bad!char"], None).is_err());
    let ip_origin = url::Url::parse("https://127.0.0.1:8443").unwrap();
    assert!(build_webauthn(&[ip_origin], None, None, &[], None).is_err());
    assert!(build_webauthn(&[], None, None, &[], None).is_err());
    let from_host = build_webauthn(&[], None, None, &[], Some("viptv.local.test:18445")).unwrap();
    assert_eq!(
        from_host.get_allowed_origins()[0].as_str(),
        "https://viptv.local.test:18445/"
    );
}

#[tokio::test]
async fn passkey_registration_list_rename_and_delete_flow() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register_account(&router, "alice", "alice-strong-password").await;

    let (status, _, body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/start",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error_code"], CODE_STEP_UP_REQUIRED);

    step_up_with_password(&router, &creds, "alice-strong-password").await;
    let (status, _, me) = send_json(
        &router,
        "GET",
        "/api/auth/me",
        Some(&creds.access_cookie),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["security"]["password_login"], true);
    assert_eq!(me["security"]["passkeys"], 0);
    assert_eq!(me["security"]["recovery_code_set"], true);
    assert_eq!(me["security"]["step_up_method"], "password");
    assert!(me["security"]["step_up_until"].as_i64().unwrap() > now());

    let mut auth1 = TestAuthenticator::new("https://tv.example", "tv.example");
    let pk1 = enroll_passkey(&router, &creds, &mut auth1, Some("Chrome on Linux")).await;
    assert_eq!(pk1["name"], "Chrome on Linux");
    assert_eq!(pk1["backed_up"], true);
    assert_eq!(pk1["transports"], json!(["internal", "hybrid"]));
    assert!(pk1["last_used_at"].is_null());

    let (status, _, start2) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/start",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let excluded = start2["publicKey"]["excludeCredentials"].as_array().unwrap();
    assert_eq!(excluded.len(), 1);
    assert_eq!(excluded[0]["id"], URL_SAFE_NO_PAD.encode(&auth1.cred_id));

    let dup_attestation = auth1.register(&start2["publicKey"]);
    let (status, _, dup_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/finish",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start2["challenge_id"],
            "credential": dup_attestation,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(dup_body["error_code"], CODE_PASSKEY_ALREADY_REGISTERED);

    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM auth_session_step_up", [])
        .unwrap();

    let pk1_id = pk1["id"].as_str().unwrap();
    let (status, _, bad_name) = send_json(
        &router,
        "PATCH",
        &format!("/api/auth/passkeys/{pk1_id}"),
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"name": "   "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_name["error_code"], CODE_INVALID_PASSKEY_NAME);

    let (status, _, long_name) = send_json(
        &router,
        "PATCH",
        &format!("/api/auth/passkeys/{pk1_id}"),
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"name": "a".repeat(65)})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(long_name["error_code"], CODE_INVALID_PASSKEY_NAME);

    let (status, _, renamed) = send_json(
        &router,
        "PATCH",
        &format!("/api/auth/passkeys/{pk1_id}"),
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"name": "  Work Laptop  "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rename failed: {renamed}");
    assert_eq!(renamed["passkey"]["name"], "Work Laptop");

    let (status, _, list) = send_json(
        &router,
        "GET",
        "/api/auth/passkeys",
        Some(&creds.access_cookie),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["passkeys"].as_array().unwrap().len(), 1);
    assert_eq!(list["passkeys"][0]["name"], "Work Laptop");
    assert_eq!(list["password_login_disabled"], false);

    let (status, _, del_err) = send_json(
        &router,
        "DELETE",
        &format!("/api/auth/passkeys/{pk1_id}"),
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(del_err["error_code"], CODE_STEP_UP_REQUIRED);

    step_up_with_password(&router, &creds, "alice-strong-password").await;
    let (status, _, del_ok) = send_json(
        &router,
        "DELETE",
        &format!("/api/auth/passkeys/{pk1_id}"),
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "delete failed: {del_ok}");
    assert_eq!(del_ok["deleted"], true);
}

#[tokio::test]
async fn passkey_discoverable_and_hinted_login_issues_sessions_and_checks_counter() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register_account(&router, "bob", "bob-strong-password").await;
    step_up_with_password(&router, &creds, "bob-strong-password").await;

    let mut auth = TestAuthenticator::new("https://tv.example", "tv.example");
    let pk = enroll_passkey(&router, &creds, &mut auth, Some("Bob Key")).await;
    assert!(pk["last_used_at"].is_null());

    let (status, _, start) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login start failed: {start}");
    assert!(start["publicKey"]["allowCredentials"]
        .as_array()
        .is_none_or(Vec::is_empty));
    assert_eq!(start["publicKey"]["userVerification"], "required");

    let assertion = auth.authenticate(&start["publicKey"]);
    let (status, headers, login_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start["challenge_id"],
            "credential": assertion,
            "device_name": "Chrome on Linux",
            "client_device_id": "browser-install-1",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login finish failed: {login_body}");
    assert_eq!(login_body["account_id"], creds.account_id);
    let new_cookie = cookie_value(&headers, "viptv_session").expect("browser cookie missing");

    let (status, _, list) = send_json(
        &router,
        "GET",
        "/api/auth/passkeys",
        Some(&new_cookie),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(list["passkeys"][0]["last_used_at"].as_i64().is_some());

    let (status, _, start_hint) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({"username": "bob", "session_kind": "device"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        start_hint["publicKey"]["allowCredentials"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let assertion2 = auth.authenticate(&start_hint["publicKey"]);
    let (status, _, dev_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_hint["challenge_id"],
            "credential": assertion2,
            "session_kind": "device",
            "device_name": "Pixel 9",
            "client_device_id": "android-install-1",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device passkey login failed: {dev_body}");
    let bearer = dev_body["access_token"].as_str().unwrap();
    let (status, _, me_dev) = send_json(
        &router,
        "GET",
        "/api/auth/me",
        None,
        None,
        Some(bearer),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me_dev["account"]["username"], "bob");

    let (status, _, start_clone) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stale_assertion = auth.authenticate_with_counter(&start_clone["publicKey"], 1);
    let (status, _, clone_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_clone["challenge_id"],
            "credential": stale_assertion,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(clone_body["error_code"], CODE_PASSKEY_VERIFICATION_FAILED);

    let (status, _, start_unk) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut rogue = TestAuthenticator::new("https://tv.example", "tv.example");
    rogue.user_handle = auth.user_handle.clone();
    let rogue_assertion = rogue.authenticate(&start_unk["publicKey"]);
    let (status, _, unk_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_unk["challenge_id"],
            "credential": rogue_assertion,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(unk_body["error_code"], CODE_PASSKEY_NOT_FOUND);

    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_accounts SET disabled=1 WHERE id=?1",
            [creds.account_id],
        )
        .unwrap();
    let (status, _, start_dis) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let dis_assertion = auth.authenticate(&start_dis["publicKey"]);
    let (status, _, _) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_dis["challenge_id"],
            "credential": dis_assertion,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn webauthn_rejects_wrong_origin_wrong_rp_id_missing_uv_replay_and_expiry() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register_account(&router, "carol", "carol-strong-password").await;
    step_up_with_password(&router, &creds, "carol-strong-password").await;

    let (status, _, _) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, start_bad_origin) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/start",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut wrong_origin_auth = TestAuthenticator::new("https://evil.example", "tv.example");
    let bad_att = wrong_origin_auth.register(&start_bad_origin["publicKey"]);
    let (status, _, body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/finish",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_bad_origin["challenge_id"],
            "credential": bad_att,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error_code"], CODE_PASSKEY_VERIFICATION_FAILED);

    let mut valid_auth = TestAuthenticator::new("https://tv.example", "tv.example");
    let good_att = valid_auth.register(&start_bad_origin["publicKey"]);
    let (status, _, replay_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/finish",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_bad_origin["challenge_id"],
            "credential": good_att,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(replay_body["error_code"], CODE_INVALID_CHALLENGE);

    let (status, _, start_bad_rp) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/start",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut wrong_rp_auth = TestAuthenticator::new("https://tv.example", "other.example");
    let bad_rp_att = wrong_rp_auth.register(&start_bad_rp["publicKey"]);
    let (status, _, _) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/finish",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_bad_rp["challenge_id"],
            "credential": bad_rp_att,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut auth = TestAuthenticator::new("https://tv.example", "tv.example");
    enroll_passkey(&router, &creds, &mut auth, Some("Carol Key")).await;

    auth.user_verified = false;
    let (status, body) = step_up_with_passkey(&router, &creds, &mut auth).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error_code"], CODE_PASSKEY_VERIFICATION_FAILED);
    auth.user_verified = true;

    let (status, _, start_login) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let assertion = auth.authenticate(&start_login["publicKey"]);
    let (status, _, _) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_login["challenge_id"],
            "credential": assertion.clone(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, replay) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": start_login["challenge_id"],
            "credential": assertion,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(replay["error_code"], CODE_INVALID_CHALLENGE);

    let (status, _, start_exp) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/start",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let exp_id = start_exp["challenge_id"].as_str().unwrap();
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_webauthn_challenges SET expires_at=?1 WHERE id=?2",
            params![now() - 10, exp_id],
        )
        .unwrap();
    let exp_assertion = auth.authenticate(&start_exp["publicKey"]);
    let (status, _, exp_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/login/finish",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "challenge_id": exp_id,
            "credential": exp_assertion,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(exp_body["error_code"], CODE_CHALLENGE_EXPIRED);
    let remaining: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM auth_webauthn_challenges WHERE id=?1",
            [exp_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn passkey_only_mode_enforces_guards_blocks_passwords_and_supports_reenable_and_recovery() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register_account(&router, "dave", "dave-initial-password").await;

    let (status, _, body) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error_code"], CODE_PASSKEY_REQUIRED);

    step_up_with_password(&router, &creds, "dave-initial-password").await;
    let mut auth1 = TestAuthenticator::new("https://tv.example", "tv.example");
    let pk1 = enroll_passkey(&router, &creds, &mut auth1, Some("Primary Key")).await;
    let pk1_id = pk1["id"].as_str().unwrap();

    let saved_recovery_hash: String = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT recovery_hash FROM auth_accounts WHERE id=?1",
            [creds.account_id],
            |row| row.get(0),
        )
        .unwrap();
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_accounts SET recovery_hash='' WHERE id=?1",
            [creds.account_id],
        )
        .unwrap();
    let (status, _, body) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error_code"], CODE_RECOVERY_CODE_REQUIRED);
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_accounts SET recovery_hash=?1 WHERE id=?2",
            params![saved_recovery_hash, creds.account_id],
        )
        .unwrap();

    let (status, _, body) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error_code"], CODE_STEP_UP_REQUIRED);

    let (status, step_body) = step_up_with_passkey(&router, &creds, &mut auth1).await;
    assert_eq!(status, StatusCode::OK, "passkey step-up failed: {step_body}");
    assert_eq!(step_body["method"], "passkey");
    let (status, _, body) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enable passkey-only failed: {body}");
    assert_eq!(body["password_login"], false);
    assert_eq!(body["password_login_disabled"], true);

    let stored_hash: String = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT password_hash FROM auth_accounts WHERE id=?1",
            [creds.account_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(stored_hash.is_empty());

    for (path, payload) in [
        (
            "/api/auth/login",
            json!({"username": "dave", "password": "dave-initial-password"}),
        ),
        (
            "/api/auth/login",
            json!({"username": "dave", "password": "wrong-password-123"}),
        ),
        (
            "/api/auth/device/login",
            json!({"username": "dave", "password": "wrong-password-123", "device_name": "Phone"}),
        ),
    ] {
        let (status, _, err) = send_json(
            &router,
            "POST",
            path,
            None,
            None,
            None,
            Some("https://tv.example"),
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "expected 403 for {path}");
        assert_eq!(err["error_code"], CODE_PASSKEY_ONLY);
    }

    let (status, _, err) = send_json(
        &router,
        "POST",
        "/api/auth/password",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({
            "current_password": "dave-initial-password",
            "new_password": "dave-brand-new-password"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error_code"], CODE_PASSKEY_ONLY);

    let (status, _, err) = send_json(
        &router,
        "POST",
        "/api/auth/step-up",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"password": "dave-initial-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["error_code"], CODE_PASSKEY_ONLY);

    let (status, _, del_err) = send_json(
        &router,
        "DELETE",
        &format!("/api/auth/passkeys/{pk1_id}"),
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(del_err["error_code"], CODE_LAST_PASSKEY_REQUIRED);

    let mut auth2 = TestAuthenticator::new("https://tv.example", "tv.example");
    let _pk2 = enroll_passkey(&router, &creds, &mut auth2, Some("Backup Key")).await;
    let (status, _, del_ok) = send_json(
        &router,
        "DELETE",
        &format!("/api/auth/passkeys/{pk1_id}"),
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "delete 1 of 2 failed: {del_ok}");

    let (status, _, short_err) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": true, "password": "short"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(short_err["error_code"], CODE_PASSWORD_TOO_SHORT);

    let (status, _, re_ok) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": true, "password": "dave-restored-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "re-enable password failed: {re_ok}");
    assert_eq!(re_ok["password_login"], true);

    let (status, _, _) = send_json(
        &router,
        "POST",
        "/api/auth/login",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({"username": "dave", "password": "dave-initial-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = send_json(
        &router,
        "POST",
        "/api/auth/login",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({"username": "dave", "password": "dave-restored-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = step_up_with_passkey(&router, &creds, &mut auth2).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&creds.access_cookie),
        Some(&creds.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, rec_body) = send_json(
        &router,
        "POST",
        "/api/auth/recover",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "username": "dave",
            "recovery_code": creds.recovery_code,
            "password": "dave-recovered-password",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "recover failed: {rec_body}");
    let (disabled_after, passkey_count_after): (i64, i64) = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT password_login_disabled,(SELECT count(*) FROM auth_passkeys WHERE account_id=auth_accounts.id) FROM auth_accounts WHERE id=?1",
            [creds.account_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(disabled_after, 0);
    assert_eq!(passkey_count_after, 0);

    let (status, _, _) = send_json(
        &router,
        "POST",
        "/api/auth/login",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({"username": "dave", "password": "dave-recovered-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn cross_account_isolation_locked_kids_profile_lockout_and_limits() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let alice = register_account(&router, "alice_iso", "alice-strong-password").await;
    let bob = register_account(&router, "bob_iso", "bob-strong-password").await;

    step_up_with_password(&router, &alice, "alice-strong-password").await;
    let mut alice_auth = TestAuthenticator::new("https://tv.example", "tv.example");
    let alice_pk = enroll_passkey(&router, &alice, &mut alice_auth, Some("Alice Key")).await;
    let alice_pk_id = alice_pk["id"].as_str().unwrap();

    step_up_with_password(&router, &bob, "bob-strong-password").await;
    let (status, _, body) = send_json(
        &router,
        "PATCH",
        &format!("/api/auth/passkeys/{alice_pk_id}"),
        Some(&bob.access_cookie),
        Some(&bob.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"name": "Hijacked"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error_code"], CODE_PASSKEY_NOT_FOUND);

    let (status, _, body) = send_json(
        &router,
        "DELETE",
        &format!("/api/auth/passkeys/{alice_pk_id}"),
        Some(&bob.access_cookie),
        Some(&bob.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error_code"], CODE_PASSKEY_NOT_FOUND);

    {
        let db = app.db.lock().unwrap();
        let pin_hash = hash_password("1234").unwrap();
        db.execute(
            "INSERT INTO profiles(name,avatar_style,avatar_seed,presentation_complete,created_at,updated_at) VALUES('Kid','critters','seed',1,1,1)",
            [],
        )
        .unwrap();
        let kid_profile_id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(?1,?2,1)",
            params![kid_profile_id, alice.account_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO auth_profiles(account_id,profile_id) VALUES(?1,?2)",
            params![alice.account_id, kid_profile_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO parent_controls(account_id,pin_hash) VALUES(?1,?2)",
            params![alice.account_id, pin_hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(?1,1,12)",
            [kid_profile_id],
        )
        .unwrap();
        db.execute(
            "UPDATE auth_sessions SET profile_id=?1 WHERE id=?2",
            params![kid_profile_id, alice.session_id],
        )
        .unwrap();
    }

    for (method, path, payload) in [
        (
            "POST",
            "/api/auth/step-up".to_owned(),
            Some(json!({"password": "alice-strong-password"})),
        ),
        ("POST", "/api/auth/passkeys/register/start".to_owned(), None),
        (
            "PATCH",
            format!("/api/auth/passkeys/{alice_pk_id}"),
            Some(json!({"name": "Kids Rename"})),
        ),
        ("DELETE", format!("/api/auth/passkeys/{alice_pk_id}"), None),
        (
            "PUT",
            "/api/auth/password-login".to_owned(),
            Some(json!({"enabled": false})),
        ),
    ] {
        let (status, _, err) = send_json(
            &router,
            method,
            &path,
            Some(&alice.access_cookie),
            Some(&alice.csrf),
            None,
            Some("https://tv.example"),
            payload,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "expected parent_required for {method} {path}");
        assert_eq!(err["error_code"], "parent_required");
    }

    for attempt in 0..5 {
        let (status, headers, err) = send_json(
            &router,
            "POST",
            "/api/auth/step-up",
            Some(&bob.access_cookie),
            Some(&bob.csrf),
            None,
            Some("https://tv.example"),
            Some(json!({"password": "totally-wrong-password"})),
        )
        .await;
        if attempt < 4 {
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(err["error_code"], CODE_PASSWORD_INCORRECT);
        } else {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(err["error_code"], "rate_limited");
            assert!(headers.contains_key(header::RETRY_AFTER));
        }
    }

    let charlie = register_account(&router, "charlie_cap", "charlie-strong-password").await;
    step_up_with_password(&router, &charlie, "charlie-strong-password").await;
    {
        let db = app.db.lock().unwrap();
        for i in 0..MAX_PASSKEYS_PER_ACCOUNT {
            db.execute(
                "INSERT INTO auth_passkeys(id,account_id,credential_id,passkey_json,name,transports,backed_up,created_at)
                 VALUES(?1,?2,?3,'{}','Key','[]',0,?4)",
                params![format!("pk-{i}"), charlie.account_id, format!("cid-{i}"), now()],
            )
            .unwrap();
        }
    }
    let (status, _, cap_body) = send_json(
        &router,
        "POST",
        "/api/auth/passkeys/register/start",
        Some(&charlie.access_cookie),
        Some(&charlie.csrf),
        None,
        Some("https://tv.example"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(cap_body["error_code"], CODE_PASSKEY_LIMIT_REACHED);

    let eve = register_account(&router, "eve_del", "eve-strong-password").await;
    step_up_with_password(&router, &eve, "eve-strong-password").await;
    let mut eve_auth = TestAuthenticator::new("https://tv.example", "tv.example");
    enroll_passkey(&router, &eve, &mut eve_auth, Some("Eve Key")).await;
    let (status, _) = step_up_with_passkey(&router, &eve, &mut eve_auth).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send_json(
        &router,
        "PUT",
        "/api/auth/password-login",
        Some(&eve.access_cookie),
        Some(&eve.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    app.db
        .lock()
        .unwrap()
        .execute("DELETE FROM auth_session_step_up WHERE session_id=?1", [&eve.session_id])
        .unwrap();
    let (status, _, del_need_stepup) = send_json(
        &router,
        "DELETE",
        "/api/auth/account",
        Some(&eve.access_cookie),
        Some(&eve.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"username": "eve_del"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(del_need_stepup["error_code"], CODE_STEP_UP_REQUIRED);

    let (status, _) = step_up_with_passkey(&router, &eve, &mut eve_auth).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send_json(
        &router,
        "DELETE",
        "/api/auth/account",
        Some(&eve.access_cookie),
        Some(&eve.csrf),
        None,
        Some("https://tv.example"),
        Some(json!({"username": "eve_del"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn paired_device_session_unlocked_kids_and_refresh_step_up_invariants() {
    let app = crate::test_support::app();
    let router = crate::router(app.clone());
    let creds = register_account(&router, "frank_dev", "frank-strong-password").await;

    {
        let db = app.db.lock().unwrap();
        let pin_hash = hash_password("5678").unwrap();
        db.execute(
            "INSERT INTO profiles(name,avatar_style,avatar_seed,presentation_complete,created_at,updated_at) VALUES('Junior','critters','seed2',1,1,1)",
            [],
        )
        .unwrap();
        let kid_id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(?1,?2,1)",
            params![kid_id, creds.account_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO auth_profiles(account_id,profile_id) VALUES(?1,?2)",
            params![creds.account_id, kid_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO parent_controls(account_id,pin_hash) VALUES(?1,?2)",
            params![creds.account_id, pin_hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(?1,1,12)",
            [kid_id],
        )
        .unwrap();
        db.execute(
            "UPDATE auth_sessions SET profile_id=?1 WHERE id=?2",
            params![kid_id, creds.session_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO parent_grants(session_id,expires) VALUES(?1,?2)",
            params![creds.session_id, now() + 300],
        )
        .unwrap();
    }
    step_up_with_password(&router, &creds, "frank-strong-password").await;
    let mut auth1 = TestAuthenticator::new("https://tv.example", "tv.example");
    let pk1 = enroll_passkey(&router, &creds, &mut auth1, Some("First Key")).await;

    let (status, _, sec_before) = send_json(
        &router,
        "GET",
        "/api/auth/security",
        Some(&creds.access_cookie),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let step_up_before = sec_before["step_up_until"].as_i64().unwrap();
    let short_until = now() + 60;
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_session_step_up SET expires_at=?1 WHERE session_id=?2",
            params![short_until, creds.session_id],
        )
        .unwrap();
    assert!(short_until <= step_up_before);

    let (status, _, dev_login) = send_json(
        &router,
        "POST",
        "/api/auth/device/login",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({
            "username": "frank_dev",
            "password": "frank-strong-password",
            "device_name": "Living Room TV",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let dev_access = dev_login["access_token"].as_str().unwrap();
    let dev_refresh = dev_login["refresh_token"].as_str().unwrap();
    let dev_sid = dev_login["session_id"].as_str().unwrap();

    let (status, _, dev_step) = send_json(
        &router,
        "POST",
        "/api/auth/step-up",
        None,
        None,
        Some(dev_access),
        Some("https://tv.example"),
        Some(json!({"password": "frank-strong-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device step-up failed: {dev_step}");
    let dev_short_until = now() + 45;
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_session_step_up SET expires_at=?1 WHERE session_id=?2",
            params![dev_short_until, dev_sid],
        )
        .unwrap();
    let (status, _, rotated) = send_json(
        &router,
        "POST",
        "/api/auth/device/refresh",
        None,
        None,
        None,
        Some("https://tv.example"),
        Some(json!({"refresh_token": dev_refresh})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rotated_access = rotated["access_token"].as_str().unwrap();
    let (status, _, sec_after) = send_json(
        &router,
        "GET",
        "/api/auth/security",
        None,
        None,
        Some(rotated_access),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sec_after["step_up_until"], dev_short_until);

    let pk1_id = pk1["id"].as_str().unwrap();
    let (status, _, renamed) = send_json(
        &router,
        "PATCH",
        &format!("/api/auth/passkeys/{pk1_id}"),
        None,
        None,
        Some(rotated_access),
        Some("https://tv.example"),
        Some(json!({"name": "TV Renamed Key"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device rename failed: {renamed}");
    assert_eq!(renamed["passkey"]["name"], "TV Renamed Key");
}

const APP_CERTIFICATE: [u8; 32] = [0x14; 32];

fn app_fingerprint(certificate: [u8; 32]) -> String {
    certificate.map(|byte| format!("{byte:02X}")).join(":")
}

fn app_origin(certificate: [u8; 32]) -> String {
    format!("android:apk-key-hash:{}", URL_SAFE_NO_PAD.encode(certificate))
}

fn app_with_certificates(certificates: &[[u8; 32]]) -> App {
    let mut app = crate::test_support::app();
    let fingerprints = certificates.iter().copied().map(app_fingerprint).collect::<Vec<_>>().join(",");
    app.android_app =
        crate::android_links::AndroidApp::parse(Some("org.viptv.app"), Some(&fingerprints)).map(Arc::new);
    app
}

async fn native_request(router: &Router, path: &str, bearer: Option<&str>, body: Value) -> (StatusCode, Value) {
    let (status, _, body) =
        send_json(router, "POST", path, None, None, bearer, Some("https://tv.example"), Some(body)).await;
    (status, body)
}

fn as_android_response(mut credential: Value) -> Value {
    credential.as_object_mut().unwrap().remove("extensions");
    credential["authenticatorAttachment"] = json!("platform");
    credential["clientExtensionResults"] = json!({"credProps": {"rk": true}});
    credential["response"]["transports"] = json!(["internal", "hybrid"]);
    credential["response"]["publicKeyAlgorithm"] = json!(-7);
    credential
}

async fn native_account(router: &Router) -> String {
    register_account(router, "dana", "dana-strong-password").await;
    let (status, session) = native_request(
        router,
        "/api/auth/device/login",
        None,
        json!({"username": "dana", "password": "dana-strong-password", "device_name": "Pixel 9"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device login failed: {session}");
    let bearer = session["access_token"].as_str().unwrap().to_owned();
    let (status, body) =
        native_request(router, "/api/auth/step-up", Some(&bearer), json!({"password": "dana-strong-password"})).await;
    assert_eq!(status, StatusCode::OK, "step-up failed: {body}");
    bearer
}

async fn native_enroll(router: &Router, bearer: &str, auth: &mut TestAuthenticator) -> (StatusCode, Value) {
    let (status, start) = native_request(router, "/api/auth/passkeys/register/start", Some(bearer), json!({})).await;
    assert_eq!(status, StatusCode::OK, "register start failed: {start}");
    let credential = as_android_response(auth.register(&start["publicKey"]));
    native_request(
        router,
        "/api/auth/passkeys/register/finish",
        Some(bearer),
        json!({"challenge_id": start["challenge_id"], "credential": credential}),
    )
    .await
}

async fn native_sign_in(router: &Router, auth: &mut TestAuthenticator) -> (StatusCode, Value) {
    let (status, start) =
        native_request(router, "/api/auth/passkeys/login/start", None, json!({"session_kind": "device"})).await;
    assert_eq!(status, StatusCode::OK, "login start failed: {start}");
    let credential = as_android_response(auth.authenticate(&start["publicKey"]));
    native_request(
        router,
        "/api/auth/passkeys/login/finish",
        None,
        json!({
            "challenge_id": start["challenge_id"],
            "credential": credential,
            "session_kind": "device",
            "device_name": "Pixel 9",
        }),
    )
    .await
}

async fn native_step_up(router: &Router, bearer: &str, auth: &mut TestAuthenticator) -> (StatusCode, Value) {
    let (status, start) = native_request(router, "/api/auth/passkeys/step-up/start", Some(bearer), json!({})).await;
    assert_eq!(status, StatusCode::OK, "step-up start failed: {start}");
    let credential = as_android_response(auth.authenticate(&start["publicKey"]));
    native_request(
        router,
        "/api/auth/passkeys/step-up/finish",
        Some(bearer),
        json!({"challenge_id": start["challenge_id"], "credential": credential}),
    )
    .await
}

#[tokio::test]
async fn android_app_passkeys_register_sign_in_and_step_up_for_every_configured_certificate() {
    let second = [0xAB; 32];
    for certificate in [APP_CERTIFICATE, second] {
        let app = app_with_certificates(&[APP_CERTIFICATE, second]);
        let router = crate::router(app);
        let bearer = native_account(&router).await;
        let mut auth = TestAuthenticator::new(&app_origin(certificate), "tv.example");
        let (status, body) = native_enroll(&router, &bearer, &mut auth).await;
        assert_eq!(status, StatusCode::OK, "register refused: {body}");
        let (status, body) = native_sign_in(&router, &mut auth).await;
        assert_eq!(status, StatusCode::OK, "sign-in refused: {body}");
        assert!(body["access_token"].is_string() && body["refresh_token"].is_string());
        let (status, body) = native_step_up(&router, &bearer, &mut auth).await;
        assert_eq!(status, StatusCode::OK, "step-up refused: {body}");
        assert_eq!(body["method"], "passkey");
    }
}

#[tokio::test]
async fn only_the_configured_android_certificates_are_accepted_as_passkey_origins() {
    let other = app_origin([0x99; 32]);
    let padded = format!("{}=", app_origin(APP_CERTIFICATE));
    let truncated = app_origin(APP_CERTIFICATE)[..40].to_owned();
    for (certificates, origin) in [
        (vec![APP_CERTIFICATE], other.as_str()),
        (vec![APP_CERTIFICATE], padded.as_str()),
        (vec![APP_CERTIFICATE], truncated.as_str()),
        (vec![APP_CERTIFICATE], "android:apk-key-hash:"),
        (vec![APP_CERTIFICATE], "https://evil.example"),
        (vec![], app_origin(APP_CERTIFICATE).as_str()),
    ] {
        let app = app_with_certificates(&certificates);
        let router = crate::router(app);
        let bearer = native_account(&router).await;

        let mut refused = TestAuthenticator::new(origin, "tv.example");
        let (status, body) = native_enroll(&router, &bearer, &mut refused).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{origin} registered");
        assert_eq!(body["error_code"], CODE_PASSKEY_VERIFICATION_FAILED);

        let mut enrolled = TestAuthenticator::new("https://tv.example", "tv.example");
        let (status, body) = native_enroll(&router, &bearer, &mut enrolled).await;
        assert_eq!(status, StatusCode::OK, "web passkey refused: {body}");
        enrolled.origin = origin.to_owned();
        let (status, body) = native_sign_in(&router, &mut enrolled).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{origin} signed in");
        assert_eq!(body["error_code"], CODE_PASSKEY_VERIFICATION_FAILED);
        assert!(body.get("access_token").is_none());
        let (status, _) = native_step_up(&router, &bearer, &mut enrolled).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{origin} stepped up");

        enrolled.origin = "https://tv.example".to_owned();
        let (status, body) = native_sign_in(&router, &mut enrolled).await;
        assert_eq!(status, StatusCode::OK, "web origin refused: {body}");
    }
}
