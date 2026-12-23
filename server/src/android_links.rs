use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;

const PACKAGE_VARIABLE: &str = "VIPTV_ANDROID_PACKAGE";
const FINGERPRINT_VARIABLE: &str = "VIPTV_ANDROID_CERT_SHA256";

fn valid_package(value: &str) -> bool {
    let mut segments = value.split('.');
    let first_ok = segments.next().is_some_and(valid_segment);
    first_ok && value.contains('.') && segments.all(valid_segment)
}

fn valid_segment(segment: &str) -> bool {
    segment.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && segment.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn certificate_digest(fingerprint: &str) -> Option<[u8; 32]> {
    let pairs: Vec<_> = fingerprint.trim().split(':').collect();
    let mut digest = [0u8; 32];
    if pairs.len() != digest.len() {
        return None;
    }
    for (byte, pair) in digest.iter_mut().zip(pairs) {
        if pair.len() != 2 || !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(digest)
}

pub(crate) struct AndroidApp {
    package: String,
    certificates: Vec<[u8; 32]>,
}

impl AndroidApp {
    pub(crate) fn parse(package: Option<&str>, fingerprints: Option<&str>) -> Option<Self> {
        let package = package.map(str::trim).filter(|p| valid_package(p))?.to_owned();
        let certificates: Vec<_> = fingerprints?.split(',').filter_map(certificate_digest).collect();
        (!certificates.is_empty()).then_some(Self { package, certificates })
    }

    pub(crate) fn from_env() -> Option<Self> {
        Self::parse(
            std::env::var(PACKAGE_VARIABLE).ok().as_deref(),
            std::env::var(FINGERPRINT_VARIABLE).ok().as_deref(),
        )
    }

    pub(crate) fn statements(&self) -> String {
        let fingerprints: Vec<String> = self
            .certificates
            .iter()
            .map(|digest| digest.map(|byte| format!("{byte:02X}")).join(":"))
            .collect();
        json!([{
            "relation": [
                "delegate_permission/common.handle_all_urls",
                "delegate_permission/common.get_login_creds"
            ],
            "target": {"namespace": "android_app", "package_name": self.package, "sha256_cert_fingerprints": fingerprints}
        }])
        .to_string()
    }

    pub(crate) fn passkey_origins(&self) -> Vec<String> {
        self.certificates
            .iter()
            .map(|digest| format!("android:apk-key-hash:{}", URL_SAFE_NO_PAD.encode(digest)))
            .collect()
    }
}

pub(crate) fn response(body: Option<String>) -> Response {
    match body {
        Some(body) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "public, max-age=300"),
            ],
            body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINGERPRINT: &str = "14:6D:E9:83:C5:73:06:50:D8:EE:B9:95:2F:34:FC:64:16:A0:83:42:E6:1D:BE:A8:8A:04:96:B2:3F:CF:44:E5";

    fn statement(app: &AndroidApp) -> serde_json::Value {
        serde_json::from_str(&app.statements()).unwrap()
    }

    #[test]
    fn serves_the_statement_for_the_configured_app() {
        let value = statement(&AndroidApp::parse(Some("org.viptv.experiment"), Some(FINGERPRINT)).unwrap());
        assert_eq!(
            value[0]["relation"],
            json!(["delegate_permission/common.handle_all_urls", "delegate_permission/common.get_login_creds"])
        );
        assert_eq!(value[0]["target"]["namespace"], "android_app");
        assert_eq!(value[0]["target"]["package_name"], "org.viptv.experiment");
        assert_eq!(value[0]["target"]["sha256_cert_fingerprints"], json!([FINGERPRINT]));
    }

    #[test]
    fn lists_every_valid_fingerprint_and_normalizes_case() {
        let lower = FINGERPRINT.to_ascii_lowercase();
        let other = FINGERPRINT.replace("14:6D", "AA:BB");
        let app = AndroidApp::parse(Some("org.viptv.app"), Some(&format!("{lower}, {other}, not-a-fingerprint"))).unwrap();
        assert_eq!(statement(&app)[0]["target"]["sha256_cert_fingerprints"], json!([FINGERPRINT, other]));
        assert_eq!(app.passkey_origins().len(), 2);
    }

    #[test]
    fn derives_the_passkey_origin_android_reports_for_the_certificate() {
        let app = AndroidApp::parse(Some("org.viptv.experiment"), Some(FINGERPRINT)).unwrap();
        assert_eq!(
            app.passkey_origins(),
            ["android:apk-key-hash:FG3pg8VzBlDY7rmVLzT8ZBagg0LmHb6oigSWsj_PROU"]
        );
    }

    #[test]
    fn serves_nothing_unless_both_values_are_valid() {
        assert!(AndroidApp::parse(None, Some(FINGERPRINT)).is_none());
        assert!(AndroidApp::parse(Some("org.viptv.app"), None).is_none());
        for fingerprints in ["", "14:6D:E9", &FINGERPRINT.replace("14:", "+1:"), &format!("{FINGERPRINT}:00")] {
            assert!(AndroidApp::parse(Some("org.viptv.app"), Some(fingerprints)).is_none(), "{fingerprints}");
        }
        for package in ["", "viptv", "org..app", "org.viptv.app\"}]", "1org.app", "org.viptv app"] {
            assert!(AndroidApp::parse(Some(package), Some(FINGERPRINT)).is_none(), "{package}");
        }
    }
}
