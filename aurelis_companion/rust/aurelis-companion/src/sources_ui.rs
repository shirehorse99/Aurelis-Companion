use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Form, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::bundle_store::{BundleMeta, OwnershipWrite};
use crate::state::{now_ms, AppState};
use crate::page_shell::{self, Tab};
use crate::status_page::escape;

// Keep the choices aligned with AddIptvSourceScreens.ADDABLE_TEMPLATES.
const PROVIDERS: &[(&str, &str)] = &[
    ("xtream", "Xtream Codes"),
    ("m3u", "M3U playlist"),
    ("enigma2", "Enigma2"),
    ("stalker", "Stalker portal"),
    ("hdhomerun", "HDHomeRun"),
    ("tvheadend", "TVHeadend"),
    ("plex", "Plex"),
    ("emby", "Emby"),
    ("jellyfin", "Jellyfin"),
    ("cctv", "RTSP / HLS camera"),
    ("unifi-protect", "UniFi Protect"),
    ("onvif", "ONVIF"),
    ("hikvision", "Hikvision"),
    ("dahua", "Dahua"),
    ("ring", "Ring"),
    ("blink", "Blink"),
    ("local-media", "Local / NAS media"),
    ("kodi", "Kodi"),
    ("coreelec", "CoreELEC"),
    ("xmltv", "XMLTV guide"),
];

#[derive(Deserialize)]
pub struct SourceEdit {
    revision: u64,
    action: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    address: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    mac: String,
    #[serde(default)]
    auth: String,
    #[serde(default)]
    totp: String,
}

fn label(kind: &str) -> &str {
    PROVIDERS
        .iter()
        .find(|(key, _)| *key == kind)
        .map_or(kind, |(_, name)| *name)
}

fn secure_source_response(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'"),
        (header::REFERRER_POLICY, "same-origin"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        headers.insert(name, header::HeaderValue::from_static(value));
    }
    response
}

fn page_html(content: &str) -> String {
    let mut h = page_shell::open(Tab::Sources, "", "");
    h.push_str(&page_shell::heading("Sources", "Where the household's channels, films and series come from.", ""));
    h.push_str(content);
    h.push_str(page_shell::CLOSE);
    h
}

fn page(status: StatusCode, content: &str) -> Response {
    secure_source_response((status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], page_html(content)).into_response())
}

fn problem(status: StatusCode, message: &str, back: &str) -> Response {
    page(
        status,
        &format!(
            r#"<p role="alert">{}</p><p><a href="{back}">Back to Sources</a></p>"#,
            escape(message)
        ),
    )
}

struct Revision {
    key: [u8; 32],
    meta: BundleMeta,
    bundle: Value,
}

/// A source on the household's list, by kind and name alone.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub kind: String,
    pub name: String,
}

/// The household's sources, or None while there is no list to read.
pub async fn listed(state: &AppState) -> Option<Vec<Listed>> {
    let held = load(state).await.ok()?;
    let of = |s: &Value| Some(Listed { kind: s["type"].as_str()?.trim().to_ascii_lowercase(), name: s["name"].as_str()?.trim().to_string() });
    Some(held.bundle["sources"].as_array()?.iter().filter_map(of).collect())
}

async fn load(state: &AppState) -> Result<Revision, (StatusCode, &'static str)> {
    let key = state.auth.household_secret().ok_or((
        StatusCode::CONFLICT,
        "Pair Companion to your household first.",
    ))?;
    let (bytes, meta) = state
        .bundle
        .get()
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not read the household revision.",
            )
        })?
        .ok_or((
            StatusCode::CONFLICT,
            "Wait for the household master to share its settings.",
        ))?;
    let bundle: Value = std::str::from_utf8(&bytes)
        .ok()
        .and_then(crate::auth::unb64)
        .and_then(|sealed| companion_protocol::seal::open(&sealed, &key))
        .and_then(|plain| serde_json::from_slice(&plain).ok())
        .filter(|value: &Value| {
            value["at"].as_u64() == Some(meta.captured_at_ms)
                && value["master"] == true
                && value["sources"].is_array()
        })
        .ok_or((
            StatusCode::CONFLICT,
            "The household revision could not be verified.",
        ))?;
    if state.auth.household_secret() != Some(key) {
        return Err((StatusCode::CONFLICT, "Pairing changed. Reload Sources."));
    }
    Ok(Revision { key, meta, bundle })
}

pub async fn get(
    State(state): State<Arc<AppState>>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Response {
    if !crate::operator_request(peer, &headers) {
        return problem(
            StatusCode::FORBIDDEN,
            "Open Sources from the Home Assistant panel.",
            "sources",
        );
    }
    let Revision { meta, bundle, .. } = match load(&state).await {
        Ok(revision) => revision,
        Err((code, reason)) => return problem(code, reason, "sources"),
    };
    page(StatusCode::OK, &render(&bundle, meta))
}

fn render(bundle: &Value, meta: BundleMeta) -> String {
    let mut body = String::new();
    if meta.companion_owned {
        body.push_str("<p>Changes sync to TVs with household sharing enabled.</p>");
    } else {
        body.push_str("<p>The household master owns Sources. To edit them here, transfer shared settings to Companion in the master TV’s Companion settings.</p>");
    }
    body.push_str(r#"<section><h2>Household sources</h2><ul class="rows source-list">"#);
    for source in bundle["sources"].as_array().into_iter().flatten() {
        let (Some(id), Some(name), Some(kind)) = (
            source["id"].as_str(),
            source["name"].as_str(),
            source["type"].as_str(),
        ) else {
            continue;
        };
        body.push_str(&format!("<li><div class=\"pair\"><strong>{}</strong><span class=\"job-meta\">{}</span></div>", escape(name), escape(label(kind))));
        if meta.companion_owned {
            body.push_str(&format!(r#"<details><summary>Remove {}</summary>
                <p>This removes the source from TVs that use these household settings.</p>
                <form method="post" action="ui/source">
                    <input type="hidden" name="action" value="remove"><input type="hidden" name="id" value="{}">
                    <input type="hidden" name="revision" value="{}"><button type="submit">Remove from household</button>
                </form></details>"#, escape(name), escape(id), meta.captured_at_ms));
        }
        body.push_str("</li>");
    }
    if bundle["sources"].as_array().is_some_and(Vec::is_empty) {
        body.push_str("<li>No sources configured.</li>");
    }
    body.push_str("</ul></section>");
    if meta.companion_owned {
        body.push_str(&format!(r#"<section><h2>Add a source</h2>
            <form class="source-form" method="post" action="ui/source" autocomplete="off">
            <input type="hidden" name="action" value="add"><input type="hidden" name="revision" value="{}">
            <label>Provider <select name="kind" required><option value="">Choose provider</option>"#, meta.captured_at_ms));
        for (kind, name) in PROVIDERS {
            body.push_str(&format!(r#"<option value="{kind}">{name}</option>"#));
        }
        body.push_str(r#"</select></label>
            <label>Display name <input name="name" required maxlength="100"></label>
            <label>Server, playlist or stream address <input name="address" inputmode="url" maxlength="4096" spellcheck="false"></label>
            <p>Use a full address including its scheme. For Ring and Blink the bridge address is optional. Local folders must be set up on the TV that can access them.</p>
            <details><summary>Login and provider options</summary>
                <label>Username or user ID <input name="username" maxlength="256"></label>
                <label>Password, API key or Plex token <input name="password" type="password" autocomplete="new-password" maxlength="512"></label>
                <label>Emby / Jellyfin authentication <select name="auth"><option value="api_key">API key</option><option value="password">Username and password</option></select></label>
                <label>Stalker MAC address <input name="mac" placeholder="00:1A:79:00:00:00" maxlength="17"></label>
                <label>UniFi Protect authenticator seed <input name="totp" type="password" autocomplete="new-password" maxlength="256"></label>
            </details>
            <button type="submit">Add source</button></form></section>"#);
    }
    body
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

fn address_key(address: &str) -> String {
    address.trim().trim_end_matches('/').to_lowercase()
}

fn validated_address(kind: &str, address: &str) -> Result<String, &'static str> {
    if address.is_empty() && matches!(kind, "ring" | "blink") {
        return Ok(String::new());
    }
    let parsed =
        reqwest::Url::parse(address).map_err(|_| "Enter a complete address with its scheme.")?;
    let supported = match kind {
        "local-media" => matches!(parsed.scheme(), "smb" | "dlna" | "upnp" | "http" | "https"),
        "cctv" | "ring" | "blink" => matches!(parsed.scheme(), "rtsp" | "rtsps" | "http" | "https"),
        "hdhomerun" => matches!(parsed.scheme(), "hdhomerun" | "http" | "https"),
        "tvheadend" => matches!(parsed.scheme(), "htsp" | "http" | "https"),
        _ => matches!(parsed.scheme(), "http" | "https"),
    };
    if !supported || !parsed.has_host() {
        return Err("Enter a network address supported by this provider.");
    }
    if parsed.host_str() == Some("github.com") && matches!(parsed.scheme(), "http" | "https") {
        if let Some((owner_repo, branch_path)) =
            parsed.path().trim_start_matches('/').split_once("/blob/")
        {
            if owner_repo.split('/').count() == 2 && !branch_path.is_empty() {
                return Ok(format!(
                    "https://raw.githubusercontent.com/{owner_repo}/{branch_path}"
                ));
            }
        }
    }
    Ok(address.to_owned())
}

fn change(bundle: &mut Value, edit: SourceEdit, revision: u64) -> Result<(), &'static str> {
    let sources = bundle["sources"]
        .as_array_mut()
        .ok_or("The household source list is invalid.")?;
    if edit.action == "remove" {
        let index = sources
            .iter()
            .position(|s| !edit.id.is_empty() && text(s, "id") == edit.id)
            .ok_or("The source is already gone. Reload Sources.")?;
        let removed = sources.remove(index);
        let address = address_key(text(&removed, "url"));
        let shared_address = sources
            .iter()
            .any(|s| address_key(text(s, "url")) == address);
        let mut removals = bundle["removed"].as_array().cloned().unwrap_or_default();
        removals.retain(|s| text(s, "id") != edit.id);
        // Older TVs can safely fall back to an address only if nothing else uses it.
        removals.insert(
            0,
            json!({
                "id": edit.id, "u": if shared_address { "" } else { address.as_str() },
                "address": address, "type": text(&removed, "type"), "account": text(&removed, "u"),
                "mac": text(&removed["set"], "mac"), "n": text(&removed, "name"), "at": revision
            }),
        );
        removals.truncate(50);
        bundle["removed"] = Value::Array(removals);
        return Ok(());
    }
    if edit.action != "add" || !PROVIDERS.iter().any(|(key, _)| *key == edit.kind) {
        return Err("Choose a supported source provider.");
    }
    let kind = edit.kind.as_str();
    let name = edit.name.trim();
    let user = edit.username.trim();
    let pass = edit.password.trim();
    let mac = edit.mac.trim();
    let totp = edit.totp.trim();
    let auth = if edit.auth == "password" {
        "password"
    } else {
        "api_key"
    };
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("Enter a source display name.");
    }
    if name.len() > 400
        || edit.address.len() > 4096
        || user.len() > 256
        || pass.len() > 512
        || totp.len() > 256
    {
        return Err("One of the source fields is too long.");
    }
    if matches!(
        kind,
        "xtream" | "onvif" | "hikvision" | "dahua" | "unifi-protect" | "ring" | "blink"
    ) || (matches!(kind, "emby" | "jellyfin") && auth == "password")
    {
        if user.is_empty() || pass.is_empty() {
            return Err("This provider needs a username and password.");
        }
    } else if matches!(kind, "plex" | "emby" | "jellyfin") && pass.is_empty() {
        return Err("Enter the API key or token for this provider.");
    }
    if kind == "stalker"
        && !(mac.split(':').count() == 6
            && mac
                .split(':')
                .all(|octet| octet.len() == 2 && octet.bytes().all(|b| b.is_ascii_hexdigit())))
    {
        return Err("Enter a MAC address in the form 00:1A:79:00:00:00.");
    }
    let address = validated_address(kind, edit.address.trim())?;
    let key = address_key(&address);
    if sources.iter().any(|s| {
        text(s, "type") == kind
            && address_key(text(s, "url")) == key
            && text(s, "u").eq_ignore_ascii_case(user)
            && (kind != "stalker" || text(&s["set"], "mac").eq_ignore_ascii_case(mac))
    }) {
        return Err("That source is already in the household.");
    }
    let mut random = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut random);
    let id = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut settings = json!({"name": name});
    if matches!(kind, "emby" | "jellyfin") {
        settings["embyAuth"] = json!(auth);
    }
    if kind == "stalker" {
        settings["mac"] = json!(mac);
    }
    if kind == "unifi-protect" && !totp.is_empty() {
        settings["totp"] = json!(totp);
    }
    let mut source = json!({"id": id, "name": name, "type": kind, "url": address, "set": settings});
    if !user.is_empty() {
        source["u"] = json!(user);
    }
    if !pass.is_empty() {
        source["p"] = json!(pass);
    }
    sources.push(source);
    Ok(())
}

pub async fn post(
    State(state): State<Arc<AppState>>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    form: Result<Form<SourceEdit>, axum::extract::rejection::FormRejection>,
) -> Response {
    if !crate::operator_request(peer, &headers) {
        return problem(
            StatusCode::FORBIDDEN,
            "Open Sources from the Home Assistant panel.",
            "../sources",
        );
    }
    if let Err(response) = crate::check_same_origin(&headers) {
        return secure_source_response(response);
    }
    let Ok(Form(edit)) = form else {
        return problem(
            StatusCode::BAD_REQUEST,
            "The source form could not be read.",
            "../sources",
        );
    };
    let Revision {
        key,
        meta,
        mut bundle,
    } = match load(&state).await {
        Ok(revision) => revision,
        Err((code, reason)) => return problem(code, reason, "../sources"),
    };
    if !meta.companion_owned || edit.revision != meta.captured_at_ms {
        return problem(
            StatusCode::CONFLICT,
            "Household settings changed. Reload Sources before saving.",
            "../sources",
        );
    }
    let revision = (now_ms().max(0) as u64).max(meta.captured_at_ms + 1);
    if let Err(reason) = change(&mut bundle, edit, revision) {
        return problem(StatusCode::BAD_REQUEST, reason, "../sources");
    }
    bundle["at"] = json!(revision);
    let sealed = STANDARD_NO_PAD
        .encode(companion_protocol::seal::seal(
            bundle.to_string().as_bytes(),
            &key,
        ))
        .into_bytes();
    let size = sealed.len() as u64;
    let result = state
        .bundle
        .put(
            sealed,
            revision,
            Some(OwnershipWrite {
                expected_revision: meta.captured_at_ms,
                companion_owned: true,
            }),
            || state.auth.household_secret() == Some(key),
            async {
                state
                    .stores
                    .budget
                    .check_floor(size)
                    .await
                    .map_err(|r| r.reason)
            },
        )
        .await;
    match result {
        Ok(_) => {
            secure_source_response((StatusCode::SEE_OTHER, [(header::LOCATION, "../sources")]).into_response())
        }
        Err(error) => problem(
            error.status,
            "The change could not be saved. Reload Sources and try again.",
            "../sources",
        ),
    }
}

/// The page with two sources and the form, for `sample_pages`.
#[cfg(test)]
pub fn sample_page() -> String {
    let bundle = json!({ "sources": [{ "id": "a", "name": "Example TV", "type": "XTREAM" }, { "id": "b", "name": "Films at home", "type": "EMBY" }] });
    page_html(&render(&bundle, serde_json::from_value(json!({ "capturedAtMs": 1, "storedAtMs": 1, "bytes": 1, "companionOwned": true })).expect("the sample's settings")))
}
