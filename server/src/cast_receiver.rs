use crate::*;

const INDEX: &str = include_str!("../assets/cast-receiver/index.html");
const SCRIPT: &str = include_str!("../assets/cast-receiver/receiver.js");
const STYLE: &str = include_str!("../assets/cast-receiver/receiver.css");

fn file(content_type: &'static str, body: &'static str) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    )
        .into_response()
}

pub(crate) async fn index() -> Response {
    file("text/html; charset=utf-8", INDEX)
}

pub(crate) async fn asset(Path(asset): Path<String>) -> Response {
    match asset.as_str() {
        "receiver.js" => file("text/javascript; charset=utf-8", SCRIPT),
        "receiver.css" => file("text/css; charset=utf-8", STYLE),
        _ => (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response(),
    }
}
