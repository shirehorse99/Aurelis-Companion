use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fs::File;
use std::io::Write;

type HmacSha256 = Hmac<Sha256>;

fn main() -> std::io::Result<()> {
    let cases = vec![
        ("test-id-1.test-secret-1", 1700000000000u64),
        ("test-id-2.test-secret-2", 1700000000001u64),
        ("test-id-3.test-secret-3", 1700000000002u64),
        ("another-id.another-secret", 1700000000003u64),
    ];

    let mut file = File::create("/tmp/glm_tokens.json")?;

    for (key, now) in cases {
        let (id, secret) = key.split_once('.').expect("key must contain a dot");
        let exp = now + 3_600_000;
        let header = r#"{"alg":"HS256","sign_type":"SIGN"}"#;
        let payload = format!(r#"{{"api_key":"{id}","exp":{exp},"timestamp":{now}}}"#);
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.as_bytes()),
            URL_SAFE_NO_PAD.encode(payload.as_bytes())
        );
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
        mac.update(signing_input.as_bytes());
        let token = format!("{}.{}", signing_input, URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()));

        let json = serde_json::json!({
            "key": key,
            "nowMs": now,
            "token": token
        });
        writeln!(file, "{}", serde_json::to_string(&json).unwrap())?;
    }

    Ok(())
}